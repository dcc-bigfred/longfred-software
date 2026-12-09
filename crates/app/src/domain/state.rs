//! Domain state plus reduction of server events and menu intents.

use crate::brief::Brief;
use embassy_time::{Duration, Instant};
use log::{info, warn};
use longfred_proto::caps::{LocoSource, LocoSourceMask, ProtocolCaps};
use longfred_proto::catalog::{
    self, Catalog, LocoCatalog, neighbour_index, resolve_effective, roster_loco_id,
};
use longfred_proto::command::{ClientCommand, LocoId};
use longfred_proto::events::ServerEvent;
use longfred_proto::model::{Direction, LocoAddr, LongText, ShortText};
use longfred_proto::persist::{PersistRecord, SavedLoco, sort_static_roster_by_dcc_addr};

use crate::config::{self, buttons, network, sizes};
use crate::domain::actions::Action;
use crate::domain::last_loco::LastLoco;
use crate::domain::model::{
    self, MAX_SPEED, RosterEntry, SHORT_DCC_ADDRESS_LIMIT, ThrottleSlot, throttle_index,
};
use crate::ui::i18n;

pub const CMD_BUF: usize = config::sizes::MAX_THROTTLES * 3 + 4;
const SPEED_ECHO_DEBOUNCE_MS: u64 = 500;

pub struct DomainState {
    pub throttles: [ThrottleSlot; config::sizes::MAX_THROTTLES],
    pub current: usize,
    pub max_throttles: usize,
    pub roster: heapless::Vec<RosterEntry, { sizes::MAX_ROSTER }>,
    pub roster_count: u16,
    message: Option<(LongText, Instant)>,
    overlay_pending: Option<(LongText, u64)>,
    pub dead_man_switch_on: bool,
    pub persist: PersistRecord,
    /// Session catalogue after connect-time resolution (not written to NVS).
    pub effective_loco_source: LocoSource,
    session_caps: Option<ProtocolCaps>,
    roster_settled: bool,
    roster_wait_until: Option<Instant>,
    last_speed_sent: u8,
    last_speed_throttle: usize,
    last_speed_sent_at: Option<Instant>,
    /// Coalesced speed not yet sent (throttle index, speed); overwrites cancel earlier values.
    pending_speed: Option<(usize, u8)>,
    /// Three-position direction lever is in the centre (STOP): speed-up is
    /// refused so reversing always passes through 0 (plan v1b D25).
    lever_neutral: bool,
    /// Speed set for the current loco while the lever is in the centre and
    /// the loco stands. `ThrottleSlot::speed` stays what was sent (0), so a
    /// reconnect, handover or sleep never sends this one.
    held_speed: Option<u8>,
    /// The board has a direction lever and reported its position: the lever
    /// alone sets the direction (no toggles from keys or the encoder push).
    lever_present: bool,
    /// Driving lock-out after electrical disturbances (§8.5).
    pub disturbance: super::disturbance::Gate,
    /// Last selected locomotive: what to store, what to restore.
    last: LastLoco,
    /// Pairing with `BigFred`.
    pub registration: super::registration::Registration,
}

impl DomainState {
    pub fn new() -> Self {
        Self {
            throttles: core::array::from_fn(|_| ThrottleSlot::new()),
            current: 0,
            max_throttles: buttons::DEFAULT_THROTTLES,
            roster: heapless::Vec::new(),
            roster_count: 0,
            message: None,
            overlay_pending: None,
            dead_man_switch_on: buttons::DEAD_MAN_SWITCH_ENABLED,
            persist: PersistRecord::default(),
            effective_loco_source: LocoSource::AddressOnly,
            session_caps: None,
            roster_settled: true,
            roster_wait_until: None,
            last_speed_sent: 0,
            last_speed_throttle: 0,
            last_speed_sent_at: None,
            pending_speed: None,
            lever_neutral: false,
            held_speed: None,
            lever_present: false,
            disturbance: super::disturbance::Gate::default(),
            last: LastLoco::default(),
            registration: super::registration::Registration::new(),
        }
    }

    /// Track the direction lever's centre position (LongFred v1a / v1b
    /// three-position lever). The first call marks the lever as present.
    pub fn set_lever_neutral(&mut self, neutral: bool) {
        self.lever_neutral = neutral;
        self.lever_present = true;
    }

    /// Speed that waits for the lever to leave the centre, `None` when the
    /// loco is driven directly (also: still running since a slot change).
    #[must_use]
    pub fn held_speed(&self) -> Option<u8> {
        let waits = self.lever_neutral
            && self.current_slot_has_loco()
            && (self.held_speed.is_some() || self.current_slot().speed == 0);
        waits.then(|| self.held_speed.unwrap_or(0))
    }

    pub fn current_slot(&self) -> &ThrottleSlot {
        &self.throttles[self.current]
    }

    pub fn current_slot_has_loco(&self) -> bool {
        self.current_slot().has_loco()
    }

    /// True when any acquired slot is commanding speed greater than stop.
    pub fn any_loco_moving(&self) -> bool {
        self.throttles
            .iter()
            .take(self.max_throttles)
            .any(|slot| slot.has_loco() && slot.speed > 0)
    }

    pub fn current_forward(&self) -> bool {
        self.current_slot().direction == Direction::Forward
    }

    pub fn dead_man_switch_on(&self) -> bool {
        self.dead_man_switch_on
    }

    pub fn active_broadcast(&self) -> Option<&str> {
        let (msg, at) = self.message.as_ref()?;
        if at.elapsed().as_millis() > i18n::BROADCAST_TIMEOUT_MS {
            return None;
        }
        Some(msg.as_str())
    }

    fn current_slot_mut(&mut self) -> &mut ThrottleSlot {
        &mut self.throttles[self.current]
    }

    pub fn apply_action(
        &mut self,
        action: Action,
        pressed: bool,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        use super::disturbance::Verdict;
        match self.disturbance.check(action, Instant::now()) {
            Verdict::Pass => {}
            Verdict::Drop => {
                warn!("domain: {:?} dropped (disturbance)", Brief(&action));
                return false;
            }
            Verdict::StopOnly => return self.speed_set(0, out),
        }
        match action {
            Action::None => false,
            Action::Function(f) => {
                if pressed {
                    self.toggle_function(f, out)
                } else {
                    false
                }
            }
            Action::SpeedStop => self.speed_set(0, out),
            Action::LeverCentre => self.lever_centre(out),
            // Lever in the centre: the encoder sets the speed for later.
            Action::SpeedUp | Action::SpeedUpFast | Action::SpeedDown | Action::SpeedDownFast
                if self.held_speed().is_some() =>
            {
                let held = self.held_speed().unwrap_or(0);
                let fast = matches!(action, Action::SpeedUpFast | Action::SpeedDownFast);
                let step = self.effective_speed_step(fast);
                let speed = if matches!(action, Action::SpeedUp | Action::SpeedUpFast) {
                    held.saturating_add(step)
                } else {
                    held.saturating_sub(step)
                };
                self.hold_speed(speed, out)
            }
            Action::SpeedSet(v) if self.held_speed().is_some() => self.hold_speed(v, out),
            // Centre, but the loco still runs (slot changed): only slower.
            Action::SpeedUp | Action::SpeedUpFast if self.lever_neutral => false,
            Action::SpeedSet(v) if v > 0 && self.lever_neutral => false,
            Action::SpeedStopThenToggleDirection if self.lever_neutral => self.speed_set(0, out),
            // The lever owns the direction: a toggle would leave the loco
            // running against the lever. The encoder push only stops.
            Action::SpeedStopThenToggleDirection if self.lever_present => self.speed_set(0, out),
            Action::DirectionToggle if self.lever_present => {
                log::info!("domain: direction toggle ignored, set by the lever");
                false
            }
            Action::DirectionForward | Action::DirectionReverse if self.lever_present => {
                let dir = if action == Action::DirectionForward {
                    Direction::Forward
                } else {
                    Direction::Reverse
                };
                self.lever_direction(dir, out)
            }
            Action::SpeedUp => self.speed_up(false, out),
            Action::SpeedDown => self.speed_down(false, out),
            Action::SpeedUpFast => self.speed_up(true, out),
            Action::SpeedDownFast => self.speed_down(true, out),
            Action::SetSpeedMultiplier(m) => {
                self.persist.speed_multiplier = m;
                true
            }
            Action::SpeedStopThenToggleDirection => self.stop_then_toggle_direction(out),
            Action::SpeedSet(v) => self.speed_set(v, out),
            Action::EStop => self.estop_all(out),
            Action::EStopCurrentLoco => self.estop_current(out),
            Action::DirectionToggle => {
                let dir = opposite_slot_direction(self.current_slot().direction);
                self.change_direction(self.current, dir, out)
            }
            Action::DirectionForward => {
                self.change_direction(self.current, Direction::Forward, out)
            }
            Action::DirectionReverse => {
                self.change_direction(self.current, Direction::Reverse, out)
            }
            Action::SetMaxThrottles(n) => {
                self.set_max_throttles(usize::from(n), out);
                true
            }
            Action::NextThrottle => {
                self.select_slot((self.current + 1) % self.max_throttles);
                true
            }
            Action::Throttle(n) if n >= 1 && (n as usize) <= self.max_throttles => {
                self.select_slot(n as usize - 1);
                true
            }
            Action::ShowHideBattery | Action::Sleep => false,
            Action::Custom(n) => {
                warn!("custom command {} not configured", n);
                false
            }
            _ => false,
        }
    }

    pub fn acquire_addr(
        &mut self,
        digits: &str,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if digits.is_empty() {
            return false;
        }
        let Some(loco_id) = parse_acquire_addr(digits) else {
            return false;
        };
        let _ = self.release_all(out);
        self.acquire_loco(loco_id, ShortText::new(), out)
    }

    fn acquire_loco(
        &mut self,
        loco: LocoId,
        name: ShortText,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        let current = self.current;
        let addr = loco.to_wire();
        // The operator's own choice (the restore sets its marker afterwards).
        self.last.clear_restoring(current);
        let slot = self.current_slot_mut();
        let was_empty = slot.consist.is_empty();
        if !slot
            .consist
            .iter()
            .any(|known| known.as_str() == addr.as_str())
        {
            let mut loco_addr = LocoAddr::new();
            let _ = loco_addr.push_str(addr.as_str());
            if slot.consist.push(loco_addr).is_err() {
                warn!("consist full on throttle {}", current);
                return false;
            }
            if slot.facing.push(Direction::Forward).is_err() {
                let _ = slot.consist.pop();
                warn!("consist facing full on throttle {}", current);
                return false;
            }
        }
        if was_empty
            || slot
                .consist
                .first()
                .is_some_and(|lead| lead.as_str() == addr.as_str())
        {
            slot.name = name.clone();
        }
        info!("acquire throttle {} loco {}", current, addr.as_str());
        push_cmd(
            out,
            ClientCommand::AddLoco {
                throttle: current as u8,
                loco,
                name,
            },
        );
        true
    }

    pub fn acquire_roster(
        &mut self,
        index: usize,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        let Some(entry) = self.roster.get(index) else {
            warn!("roster acquire failed: index {} is out of range", index);
            return false;
        };
        let Some(loco) = roster_loco_id(entry.address, entry.length) else {
            warn!(
                "roster acquire failed: invalid address {}{}",
                entry.address, entry.length
            );
            return false;
        };
        let name = entry.name.clone();
        let _ = self.release_all(out);
        let ok = self.acquire_loco(loco, name, out);
        if ok {
            self.current_slot_mut().list_idx = Some(index);
        }
        ok
    }

    /// Release the current slot and acquire the neighbouring catalogue entry into it.
    pub fn select_loco(
        &mut self,
        next: bool,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if self.effective_loco_source == LocoSource::AddressOnly {
            return false;
        }
        enum Pick {
            Roster(usize),
            Addr(usize, heapless::String<8>),
        }
        let pick = {
            let cat = Catalog::for_source(
                self.effective_loco_source,
                self.roster.as_slice(),
                self.persist.static_roster.as_slice(),
            );
            let n = cat.len();
            let current = self.current_slot().list_idx.or_else(|| {
                let have = self.current_slot().consist.first()?.as_str();
                (0..n).find(|&i| cat.entry(i).is_some_and(|e| e.addr.as_str() == have))
            });
            let Some(idx) = neighbour_index(n, current, next) else {
                return false;
            };
            if current == Some(idx) {
                return false;
            }
            match cat {
                Catalog::Server(_) => Some(Pick::Roster(idx)),
                Catalog::Static(c) => c.entry(idx).map(|e| Pick::Addr(idx, e.addr)),
                Catalog::Address(_) => None,
            }
        };
        let Some(pick) = pick else {
            return false;
        };
        let (ok, idx) = match pick {
            Pick::Roster(i) => (self.acquire_roster(i, out), i),
            Pick::Addr(i, addr) => (self.acquire_addr(addr.as_str(), out), i),
        };
        if ok {
            self.current_slot_mut().list_idx = Some(idx);
        }
        ok
    }

    /// Live protocol asks the operator before taking over a busy loco.
    #[must_use]
    pub fn steal_needs_confirm(&self) -> bool {
        self.session_caps
            .is_some_and(|c| c.supports_steal() && c.steal_confirm)
    }

    /// The operator must be asked before taking `addr` on `throttle`: the
    /// protocol always asks, or the locomotive comes from the restore at
    /// start-up, which never takes a locomotive from another operator.
    #[must_use]
    pub fn steal_question_needed(&self, throttle: char, addr: &str) -> bool {
        self.steal_needs_confirm()
            || (self.session_caps.is_some_and(|c| c.supports_steal())
                && throttle_index(throttle).is_some_and(|t| self.last.is_restoring(t, addr)))
    }

    /// Operator confirmed the take-over of `loco` on `throttle`.
    pub fn steal(
        &mut self,
        throttle: u8,
        loco: LocoId,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) {
        if usize::from(throttle) < self.throttles.len() {
            self.last.clear_restoring(usize::from(throttle));
            push_cmd(out, ClientCommand::Steal { throttle, loco });
        }
    }

    /// Operator declined the take-over: release the request and empty the slot.
    pub fn decline_steal(&mut self, throttle: u8, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) {
        let index = usize::from(throttle);
        if index >= self.throttles.len() {
            return;
        }
        push_cmd(out, ClientCommand::ReleaseThrottle { throttle });
        self.clear_consist(index);
        self.throttles[index].speed = 0;
        self.show_message(i18n::tr().overlay_loco_busy);
    }

    pub fn release_all(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        push_cmd(
            out,
            ClientCommand::ReleaseThrottle {
                throttle: self.current as u8,
            },
        );
        self.clear_consist(self.current);
        self.current_slot_mut().speed = 0;
        true
    }

    /// Press toggles the function on or off. Key release is ignored by callers.
    pub fn toggle_function(
        &mut self,
        func: u8,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        let on = !self.function_latched(func);
        self.set_function(func, on, out)
    }

    fn function_latched(&self, func: u8) -> bool {
        self.current_slot()
            .functions
            .get(func as usize)
            .copied()
            .unwrap_or(false)
    }

    pub fn toggle_dead_man_switch(
        &mut self,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        self.dead_man_switch_on = !self.dead_man_switch_on;
        crate::net::DEAD_MAN.sender().send(self.dead_man_switch_on);
        push_cmd(
            out,
            ClientCommand::SetDeadManSwitch(self.dead_man_switch_on),
        );
        true
    }

    /// A held speed belongs to the loco it was set for: it ends with the slot
    /// change, so coming back never starts a loco.
    fn select_slot(&mut self, index: usize) {
        if self.current != index {
            self.held_speed = None;
            self.current = index;
        }
    }

    fn set_max_throttles(&mut self, n: usize, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) {
        let n = n.clamp(1, config::sizes::MAX_THROTTLES);
        while self.max_throttles > n {
            let idx = self.max_throttles - 1;
            self.release_throttle(idx, out);
            self.max_throttles -= 1;
        }
        self.max_throttles = n;
        if self.current >= n {
            self.select_slot(n - 1);
        }
    }

    pub fn show_message(&mut self, text: &str) {
        self.show_message_for(text, longfred_ui::i18n::OVERLAY_TIMEOUT_MS);
    }

    pub fn show_message_for(&mut self, text: &str, timeout_ms: u64) {
        let mut msg = LongText::new();
        for c in text.chars() {
            if msg.push(c).is_err() {
                break;
            }
        }
        self.queue_overlay_for(msg, timeout_ms);
    }

    pub fn take_overlay(&mut self) -> Option<(LongText, u64)> {
        self.overlay_pending.take()
    }

    fn queue_overlay(&mut self, text: LongText) {
        self.queue_overlay_for(text, longfred_ui::i18n::OVERLAY_TIMEOUT_MS);
    }

    fn queue_overlay_for(&mut self, text: LongText, timeout_ms: u64) {
        if text.as_str().trim().is_empty() {
            return;
        }
        self.message = Some((text.clone(), Instant::now()));
        self.overlay_pending = Some((text, timeout_ms));
    }

    pub fn load_persist(&mut self, rec: PersistRecord) {
        self.persist = rec;
        self.last.loaded(&self.persist.locos);
        sort_static_roster_by_dcc_addr(&mut self.persist.static_roster);
        self.refresh_effective_source();
    }

    /// Start (or restart) catalogue resolution for a live protocol session.
    pub fn ensure_session(&mut self, caps: ProtocolCaps) {
        if self.session_caps == Some(caps) {
            return;
        }
        self.session_caps = Some(caps);
        let pref = self.persist.roster_mode.as_source();
        let wait = pref == LocoSource::ServerRoster && caps.supports_source(pref);
        self.roster_settled = !wait;
        self.roster_wait_until =
            wait.then(|| Instant::now() + Duration::from_millis(catalog::ROSTER_BURST_TIMEOUT_MS));
        self.refresh_effective_source();
    }

    /// Drop session caps while retaining the last live roster during reconnect.
    pub fn end_session(&mut self) {
        if self.session_caps.is_none() {
            return;
        }
        self.session_caps = None;
        self.roster_wait_until = None;
    }

    pub fn poll_roster_timeout(&mut self, now: Instant) {
        if let Some(until) = self.roster_wait_until
            && now >= until
        {
            self.roster_settled = true;
            self.roster_wait_until = None;
            catalog::sort_roster_by_dcc_addr(&mut self.roster);
            self.refresh_effective_source();
        }
    }

    pub fn refresh_effective_source(&mut self) {
        let pref = self.persist.roster_mode.as_source();
        let supported = self
            .session_caps
            .map_or(LocoSourceMask::SHARED, |c| c.loco_sources);
        self.effective_loco_source = resolve_effective(
            pref,
            supported,
            self.roster.len(),
            self.persist.static_roster.len(),
            self.roster_settled,
        );
    }

    fn note_roster_progress(&mut self) {
        if self.roster_settled {
            self.refresh_effective_source();
            return;
        }
        if self.roster_count == 0 || !self.roster.is_empty() {
            self.roster_settled = true;
            self.roster_wait_until = None;
        }
        self.refresh_effective_source();
    }

    /// The locomotive to store now: the lead of the current slot, selected
    /// for a while, not stored yet, session up, no take-over undecided.
    pub fn loco_to_save(&mut self, now_ms: u64) -> Option<SavedLoco> {
        let lead = self.throttles[self.current]
            .consist
            .first()
            .map(LocoAddr::as_str);
        self.last
            .track(lead, self.current, self.session_caps.is_some(), now_ms)
    }

    /// `loco` was handed to the storage task.
    pub fn loco_saved(&mut self, loco: &SavedLoco) {
        self.last.stored(loco);
    }

    /// The saved locomotive to acquire, once per run and only while no slot
    /// has one.
    fn take_restore(&mut self) -> Option<LocoId> {
        if !network::RESTORE_ACQUIRED_LOCOS || !self.last.begin_restore() {
            return None;
        }
        if self
            .throttles
            .iter()
            .take(self.max_throttles)
            .any(ThrottleSlot::has_loco)
        {
            return None;
        }
        LastLoco::saved_loco(&self.persist.locos)
    }

    /// First connection: acquire the saved locomotive on the current slot
    /// like a manual pick (no speed command). It is never taken over from
    /// another operator without asking. `true` when one was acquired.
    pub fn restore_locos(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        let Some(loco) = self.take_restore() else {
            return false;
        };
        let ok = self.acquire_loco(loco, ShortText::new(), out);
        if ok {
            self.last.set_restoring(self.current, loco);
        }
        ok
    }

    /// Recreate the live MultiThrottle state after a transport reconnect.
    /// Wi-Fi → LocoNet handover, step 2 (plan v1b §7.2, D5): speed 0 and release
    /// for every acquired loco. The slots keep their locos so LocoNet can take
    /// the current one and Wi-Fi can re-acquire all of them later.
    pub fn safe_stop_all(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) {
        let max = self.max_throttles;
        for (throttle, slot) in self.throttles.iter_mut().enumerate().take(max) {
            if slot.consist.is_empty() {
                continue;
            }
            info!("handover: stop and release throttle {throttle}");
            slot.speed = 0;
            self.held_speed = None;
            push_cmd(
                out,
                ClientCommand::SetSpeed {
                    throttle: throttle as u8,
                    speed: 0,
                },
            );
            push_cmd(
                out,
                ClientCommand::ReleaseThrottle {
                    throttle: throttle as u8,
                },
            );
        }
    }

    /// First LocoNet session (§7.2 step 6, D5, D8): acquire only the current
    /// throttle slot's loco, from speed 0, direction from the lever.
    pub fn acquire_current_for_loconet(
        &mut self,
        lever: Direction,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) {
        // Nothing on any slot: bring back the last locomotive first. The
        // `AddLoco` below is the one that reaches the adapter.
        let _ = self.restore_locos(&mut heapless::Vec::new());
        let throttle = self.current;
        let slot = &mut self.throttles[throttle];
        let Some(addr) = slot.consist.first() else {
            return;
        };
        let Some(loco) = LocoId::parse(addr.as_str()) else {
            return;
        };
        let mut name = ShortText::new();
        let _ = name.push_str(addr.as_str());
        slot.speed = 0;
        slot.direction = lever;
        info!("loconet: acquire {} on throttle {throttle}", addr.as_str());
        push_cmd(
            out,
            ClientCommand::AddLoco {
                throttle: throttle as u8,
                loco,
                name,
            },
        );
        push_cmd(
            out,
            ClientCommand::SetDirection {
                throttle: throttle as u8,
                loco: None,
                dir: lever,
            },
        );
        push_cmd(
            out,
            ClientCommand::SetSpeed {
                throttle: throttle as u8,
                speed: 0,
            },
        );
    }

    /// The session on the server is a new one: the old one was ended there and its
    /// locos stopped. They stay so until the operator moves the speed.
    pub fn forget_speeds(&mut self) {
        for slot in &mut self.throttles {
            slot.speed = 0;
        }
        self.held_speed = None;
        self.pending_speed = None;
    }

    /// Acquire the locomotives again after a (re)connect. With no
    /// locomotive on any slot it restores the saved one instead (first
    /// connection only); `true` then, so the caller sets the direction.
    pub fn reacquire_session_locos(
        &mut self,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if !network::RESTORE_ACQUIRED_LOCOS {
            return false;
        }
        if !self
            .throttles
            .iter()
            .take(self.max_throttles)
            .any(ThrottleSlot::has_loco)
        {
            return self.restore_locos(out);
        }
        for (throttle, slot) in self.throttles.iter().enumerate().take(self.max_throttles) {
            if slot.consist.is_empty() {
                continue;
            }
            info!(
                "reacquire throttle {} locos={} speed={}",
                throttle,
                slot.consist.len(),
                slot.speed
            );
            for addr in &slot.consist {
                let Some(loco) = LocoId::parse(addr.as_str()) else {
                    warn!(
                        "reacquire skipped invalid address {} on throttle {}",
                        addr.as_str(),
                        throttle
                    );
                    continue;
                };
                let mut name = ShortText::new();
                let _ = name.push_str(addr.as_str());
                push_cmd(
                    out,
                    ClientCommand::AddLoco {
                        throttle: throttle as u8,
                        loco,
                        name,
                    },
                );
            }
            push_cmd(
                out,
                ClientCommand::SetDirection {
                    throttle: throttle as u8,
                    loco: None,
                    dir: slot.direction,
                },
            );
            push_cmd(
                out,
                ClientCommand::SetSpeed {
                    throttle: throttle as u8,
                    speed: slot.speed,
                },
            );
        }
        false
    }

    pub fn apply_event(
        &mut self,
        ev: ServerEvent,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        match ev {
            ServerEvent::AddressAdded {
                throttle,
                addr,
                entry,
            } => self.on_address_added(throttle, addr, entry),
            ServerEvent::AddressRemoved { throttle, addr, .. } => {
                self.on_address_removed(throttle, addr)
            }
            ServerEvent::Speed { throttle, speed } => self.on_speed_echo(throttle, speed),
            ServerEvent::DirectionLead { throttle, dir } => self.on_direction_lead(throttle, dir),
            ServerEvent::DirectionLoco {
                throttle,
                addr,
                dir,
            } => self.on_direction_loco(throttle, addr, dir),
            ServerEvent::FunctionState { throttle, func, on } => {
                self.on_function_state(throttle, func, on)
            }
            ServerEvent::RosterEntriesCount(n) => {
                self.roster_count = n;
                self.roster.clear();
                self.note_roster_progress();
                true
            }
            ServerEvent::RosterEntry {
                index,
                name,
                address,
                length,
            } => {
                let changed = self.on_roster_entry(index, name, address, length);
                self.note_roster_progress();
                self.fill_empty_names() || changed
            }
            ServerEvent::Message(text) => self.on_broadcast(text),
            ServerEvent::Alert(text) => self.on_alert(text),
            // The task opens the confirmation dialog instead (plan v1b D11).
            ServerEvent::StealNeeded { throttle, addr, .. }
                if self.steal_question_needed(throttle, addr.as_str()) =>
            {
                if let Some(idx) = throttle_index(throttle) {
                    self.last.open_steal(idx);
                }
                false
            }
            ServerEvent::StealNeeded { throttle, addr, .. } => {
                if self.session_caps.is_some_and(|c| c.supports_steal()) {
                    let idx = throttle_index(throttle).unwrap_or(self.current);
                    self.last.open_steal(idx);
                    push_cmd(
                        out,
                        ClientCommand::Steal {
                            throttle: idx as u8,
                            loco: LocoId::parse(addr.as_str()).unwrap_or(LocoId {
                                addr: 0,
                                long: false,
                            }),
                        },
                    );
                } else {
                    if let Some(idx) = throttle_index(throttle) {
                        self.last.clear_restoring(idx);
                    }
                    self.show_message(i18n::tr().overlay_loco_busy);
                }
                false
            }
            ServerEvent::HeartbeatConfig { .. }
            | ServerEvent::Version(_)
            | ServerEvent::ServerType(_)
            | ServerEvent::ServerDescription(_)
            | ServerEvent::WebPort(_)
            | ServerEvent::PairingRequired
            | ServerEvent::PairingSucceeded(_)
            | ServerEvent::Unknown(_) => false,
        }
    }

    fn on_broadcast(&mut self, text: LongText) -> bool {
        let s = text.as_str();
        if s == "Connected" || s.starts_with("Connecting") {
            return false;
        }
        self.queue_overlay(text);
        true
    }

    fn on_alert(&mut self, text: LongText) -> bool {
        if text.as_str() == "Not paired" {
            return false;
        }
        if text.as_str().contains("steal") {
            if !self.session_caps.is_some_and(|c| c.supports_steal()) {
                self.show_message(i18n::tr().overlay_loco_busy);
            }
            return false;
        }
        self.queue_overlay(text);
        true
    }

    fn release_throttle(&mut self, index: usize, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) {
        if self.throttles[index].has_loco() {
            push_cmd(
                out,
                ClientCommand::ReleaseThrottle {
                    throttle: index as u8,
                },
            );
            self.clear_consist(index);
            self.throttles[index].speed = 0;
        }
    }

    fn clear_consist(&mut self, index: usize) {
        self.last.clear_restoring(index);
        self.last.close_steal(index);
        if index == self.current {
            self.held_speed = None;
        }
        let slot = &mut self.throttles[index];
        slot.consist.clear();
        slot.facing.clear();
        slot.name.clear();
        slot.functions = [false; config::sizes::MAX_FUNCTIONS];
    }

    fn on_address_added(&mut self, throttle: char, addr: LocoAddr, entry: LongText) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        // Acquired: nothing is undecided any more.
        self.last.clear_restoring(idx);
        self.last.close_steal(idx);
        let name = self.name_for_address(&addr, entry.as_str());
        let slot = &mut self.throttles[idx];
        if slot.consist.iter().any(|known| known == &addr) {
            if slot.name.is_empty()
                && slot.consist.first().is_some_and(|lead| lead == &addr)
                && !name.is_empty()
            {
                slot.name = name;
                return true;
            }
            return false;
        }
        let was_empty = slot.consist.is_empty();
        if slot.consist.push(addr).is_err() {
            warn!("consist full on throttle {}", throttle);
            return false;
        }
        let _ = slot.facing.push(Direction::Forward);
        if was_empty {
            slot.name = name;
        }
        true
    }

    /// A locomotive acquired before the roster arrived gets its name from the
    /// roster entry. `true` when a name was filled in.
    fn fill_empty_names(&mut self) -> bool {
        let mut filled = false;
        for idx in 0..self.max_throttles {
            let slot = &self.throttles[idx];
            let Some(lead) = slot.consist.first().filter(|_| slot.name.is_empty()) else {
                continue;
            };
            let name = self.name_for_address(lead, "");
            if !name.is_empty() {
                self.throttles[idx].name = name;
                filled = true;
            }
        }
        filled
    }

    fn name_for_address(&self, addr: &LocoAddr, event_entry: &str) -> ShortText {
        let mut name = ShortText::new();
        if !event_entry.is_empty() && event_entry != addr.as_str() {
            let _ = name.push_str(event_entry);
            return name;
        }
        if let Some(entry) = self.roster.iter().find(|entry| {
            roster_loco_id(entry.address, entry.length)
                .is_some_and(|loco| loco.to_wire().as_str() == addr.as_str())
        }) {
            let _ = name.push_str(entry.name.as_str());
        }
        name
    }

    fn on_address_removed(&mut self, throttle: char, addr: LocoAddr) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        self.last.clear_restoring(idx);
        self.last.close_steal(idx);
        if addr.as_str() == "*" {
            self.clear_consist(idx);
            self.throttles[idx].speed = 0;
            return true;
        }
        let slot = &mut self.throttles[idx];
        if let Some(pos) = slot.consist.iter().position(|a| a == &addr) {
            slot.consist.remove(pos);
            if pos < slot.facing.len() {
                slot.facing.remove(pos);
            }
            if pos == 0 {
                slot.name.clear();
            }
            if slot.consist.is_empty() {
                slot.speed = 0;
                if idx == self.current {
                    self.held_speed = None;
                }
            }
            return true;
        }
        false
    }

    fn on_speed_echo(&mut self, throttle: char, speed: u8) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        if let Some(at) = self.last_speed_sent_at {
            if idx == self.last_speed_throttle
                && speed == self.last_speed_sent
                && at.elapsed().as_millis() < SPEED_ECHO_DEBOUNCE_MS
            {
                // Confirms the last command. It also undoes the late echo of an
                // older one, unless a newer speed is waiting to be sent.
                if self.pending_speed.is_none_or(|(i, _)| i != idx) {
                    self.throttles[idx].speed = speed;
                }
                return false;
            }
        }
        self.throttles[idx].speed = speed;
        true
    }

    fn on_direction_lead(&mut self, throttle: char, dir: Direction) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        let slot = &mut self.throttles[idx];
        slot.direction = dir;
        if !slot.facing.is_empty() {
            slot.facing[0] = dir;
        }
        true
    }

    fn on_direction_loco(&mut self, throttle: char, addr: LocoAddr, dir: Direction) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        let slot = &mut self.throttles[idx];
        if let Some(pos) = slot.consist.iter().position(|a| a == &addr) {
            if pos < slot.facing.len() {
                slot.facing[pos] = dir;
            }
            return true;
        }
        false
    }

    fn on_function_state(&mut self, throttle: char, func: u8, on: bool) -> bool {
        let Some(idx) = throttle_index(throttle) else {
            return false;
        };
        if (func as usize) < config::sizes::MAX_FUNCTIONS {
            self.throttles[idx].functions[func as usize] = on;
            return true;
        }
        false
    }

    fn on_roster_entry(
        &mut self,
        index: u16,
        name: longfred_proto::model::ShortText,
        address: i32,
        length: char,
    ) -> bool {
        let entry = RosterEntry {
            name,
            address,
            length,
        };
        if (index as usize) < self.roster.len() {
            self.roster[index as usize] = entry;
        } else if self.roster.push(entry).is_err() {
            warn!("roster full");
        }
        if self.roster.len() as u16 == self.roster_count {
            catalog::sort_roster_by_dcc_addr(&mut self.roster);
        }
        true
    }

    fn set_function(
        &mut self,
        func: u8,
        on: bool,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        push_cmd(
            out,
            ClientCommand::SetFunction {
                throttle: self.current as u8,
                func,
                on,
                all: true,
            },
        );
        if (func as usize) < config::sizes::MAX_FUNCTIONS {
            self.current_slot_mut().functions[func as usize] = on;
        }
        true
    }

    fn speed_up(&mut self, fast: bool, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        let step = self.effective_speed_step(fast);
        let new_speed = self
            .current_slot()
            .speed
            .saturating_add(step)
            .min(MAX_SPEED);
        self.speed_set(new_speed, out)
    }

    fn speed_down(&mut self, fast: bool, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        let step = self.effective_speed_step(fast);
        let new_speed = self.current_slot().speed.saturating_sub(step);
        self.speed_set(new_speed, out)
    }

    fn effective_speed_step(&self, fast: bool) -> u8 {
        let base = buttons::SPEED_STEP;
        let mult = if fast {
            buttons::SPEED_STEP_MULTIPLIER
        } else {
            1
        };
        self.persist
            .speed_multiplier
            .apply(base.saturating_mul(mult))
    }

    fn speed_set(&mut self, speed: u8, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        let speed = speed.min(MAX_SPEED);
        // Always update local state immediately for responsive UI.
        self.current_slot_mut().speed = speed;
        self.held_speed = None;

        let now = Instant::now();
        let window = Duration::from_millis(network::SPEED_COALESCE_WINDOW_MS);
        let due = self
            .last_speed_sent_at
            .map_or(true, |at| now.duration_since(at) >= window);

        // Stop is safety-critical: send immediately and drop any pending coalesce.
        if speed == 0 || due {
            let idx = self.current;
            self.emit_speed(idx, speed, out, now);
        } else {
            // Coalesce: overwrite pending (cancels intermediate values).
            self.pending_speed = Some((self.current, speed));
        }
        true
    }

    fn emit_speed(
        &mut self,
        throttle: usize,
        speed: u8,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
        now: Instant,
    ) {
        push_cmd(
            out,
            ClientCommand::SetSpeed {
                throttle: throttle as u8,
                speed,
            },
        );
        self.last_speed_sent = speed;
        self.last_speed_throttle = throttle;
        self.last_speed_sent_at = Some(now);
        self.pending_speed = None;
    }

    /// Trailing flush: send the last coalesced speed after the window elapses.
    pub fn flush_pending_speed(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) {
        let Some((idx, speed)) = self.pending_speed else {
            return;
        };
        let now = Instant::now();
        let window = Duration::from_millis(network::SPEED_COALESCE_WINDOW_MS);
        let due = self
            .last_speed_sent_at
            .map_or(true, |at| now.duration_since(at) >= window);
        if due {
            self.emit_speed(idx, speed, out, now);
        }
    }

    /// Lever in the centre: the loco stops, its speed is kept for later.
    fn lever_centre(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot_has_loco() {
            return false;
        }
        let held = self.held_speed.unwrap_or(self.current_slot().speed);
        let _ = self.speed_set(0, out);
        self.held_speed = Some(held);
        true
    }

    /// Set the speed for when the lever leaves the centre; the loco stands.
    fn hold_speed(&mut self, speed: u8, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if self.current_slot().speed != 0 {
            let _ = self.speed_set(0, out);
        }
        self.held_speed = Some(speed.min(MAX_SPEED));
        true
    }

    /// Direction from the lever, then the speed kept in the centre. A quick
    /// flip can pass the centre faster than the debounce: a reversal at speed
    /// stops the loco first and goes on at the same speed.
    fn lever_direction(
        &mut self,
        dir: Direction,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        let slot = self.current_slot();
        let speed = slot.speed;
        let reversal = speed != 0 && slot.direction != dir;
        // Also called with the lever in the centre (loco just acquired).
        let go_on = if self.lever_neutral {
            None
        } else {
            self.held_speed.take().or(reversal.then_some(speed))
        };
        if reversal {
            let _ = self.speed_set(0, out);
        }
        let _ = self.change_direction(self.current, dir, out);
        if let Some(speed) = go_on.filter(|s| *s > 0) {
            let _ = self.speed_set(speed, out);
        }
        true
    }

    fn stop_then_toggle_direction(
        &mut self,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        if self.current_slot().speed != 0 {
            return self.speed_set(0, out);
        }
        if buttons::TOGGLE_DIRECTION_WHEN_STATIONARY {
            let dir = opposite_slot_direction(self.current_slot().direction);
            return self.change_direction(self.current, dir, out);
        }
        false
    }

    fn change_direction(
        &mut self,
        index: usize,
        dir: Direction,
        out: &mut heapless::Vec<ClientCommand, CMD_BUF>,
    ) -> bool {
        let slot = &self.throttles[index];
        if slot.consist.is_empty() {
            return false;
        }
        if slot.consist.len() == 1 {
            push_cmd(
                out,
                ClientCommand::SetDirection {
                    throttle: index as u8,
                    loco: None,
                    dir,
                },
            );
        } else {
            let lead_facing = slot.facing.first().copied().unwrap_or(slot.direction);
            for i in 1..slot.consist.len() {
                let loco = slot.consist[i].as_str();
                let loco_facing = slot.facing.get(i).copied().unwrap_or(lead_facing);
                let target = if loco_facing == lead_facing {
                    dir
                } else {
                    model::opposite(dir)
                };
                push_cmd(
                    out,
                    ClientCommand::SetDirection {
                        throttle: index as u8,
                        loco: LocoId::parse(loco),
                        dir: target,
                    },
                );
            }
            let lead = slot.consist[0].as_str();
            push_cmd(
                out,
                ClientCommand::SetDirection {
                    throttle: index as u8,
                    loco: LocoId::parse(lead),
                    dir,
                },
            );
        }

        let slot = &mut self.throttles[index];
        slot.direction = dir;
        if !slot.facing.is_empty() {
            slot.facing[0] = dir;
        }
        true
    }

    fn estop_all(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        let mut changed = false;
        self.pending_speed = None;
        self.held_speed = None;
        for i in 0..self.max_throttles {
            if self.throttles[i].has_loco() {
                push_cmd(out, ClientCommand::EStop { throttle: i as u8 });
                self.throttles[i].speed = 0;
                changed = true;
            }
        }
        changed
    }

    fn estop_current(&mut self, out: &mut heapless::Vec<ClientCommand, CMD_BUF>) -> bool {
        if !self.current_slot().has_loco() {
            return false;
        }
        self.pending_speed = None;
        self.held_speed = None;
        push_cmd(
            out,
            ClientCommand::EStop {
                throttle: self.current as u8,
            },
        );
        self.current_slot_mut().speed = 0;
        true
    }
}

fn opposite_slot_direction(dir: Direction) -> Direction {
    model::opposite(dir)
}

pub(super) fn parse_acquire_addr(digits: &str) -> Option<LocoId> {
    match digits.as_bytes().first() {
        Some(b'S' | b's' | b'L' | b'l') => LocoId::parse(digits),
        _ => LocoId::parse(build_loco_addr(digits)?.as_str()),
    }
}

fn build_loco_addr(digits: &str) -> Option<LocoAddr> {
    let addr: u32 = digits.parse().ok()?;
    let mut s = LocoAddr::new();
    if addr > SHORT_DCC_ADDRESS_LIMIT || (digits.starts_with('0') && digits.len() > 1) {
        let _ = s.push('L');
    } else {
        let _ = s.push('S');
    }
    let _ = s.push_str(digits);
    Some(s)
}

fn push_cmd(out: &mut heapless::Vec<ClientCommand, CMD_BUF>, cmd: ClientCommand) {
    if out.push(cmd).is_err() {
        warn!("command buffer full");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn disturbance_blocks_speed_up_but_not_stop() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        out.clear();
        state.disturbance.note(Instant::now());
        assert!(!state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(out.is_empty());
        assert_eq!(state.current_slot().speed, 0);
        assert!(!state.apply_action(Action::DirectionReverse, true, &mut out));
        assert!(state.current_forward());
        assert!(state.apply_action(Action::EStop, true, &mut out));
        assert!(!out.is_empty());
    }

    fn speeds(out: &[ClientCommand]) -> heapless::Vec<u8, 8> {
        out.iter()
            .filter_map(|c| match c {
                ClientCommand::SetSpeed { speed, .. } => Some(*speed),
                _ => None,
            })
            .collect()
    }

    fn directions(out: &[ClientCommand]) -> heapless::Vec<Direction, 8> {
        out.iter()
            .filter_map(|c| match c {
                ClientCommand::SetDirection { dir, .. } => Some(*dir),
                _ => None,
            })
            .collect()
    }

    /// Loco 3 driven forward at `speed` with a three-position lever.
    fn with_lever(speed: u8) -> DomainState {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        state.set_lever_neutral(false);
        assert!(state.apply_action(Action::DirectionForward, true, &mut out));
        assert!(state.apply_action(Action::SpeedSet(speed), true, &mut out));
        state.emit_speed(0, speed, &mut out, Instant::now());
        state
    }

    fn centre(state: &mut DomainState) -> heapless::Vec<ClientCommand, CMD_BUF> {
        let mut out = heapless::Vec::new();
        state.set_lever_neutral(true);
        assert!(state.apply_action(Action::LeverCentre, true, &mut out));
        out
    }

    /// Move the lever to `action`'s direction and let the coalesced speed out.
    fn leave_centre(
        state: &mut DomainState,
        action: Action,
    ) -> heapless::Vec<ClientCommand, CMD_BUF> {
        let mut out = heapless::Vec::new();
        state.set_lever_neutral(false);
        assert!(state.apply_action(action, true, &mut out));
        state.last_speed_sent_at = None;
        state.flush_pending_speed(&mut out);
        out
    }

    #[test]
    fn lever_centre_sends_zero_and_the_speed_comes_back_in_the_new_direction() {
        let mut state = with_lever(40);
        let out = centre(&mut state);
        assert_eq!(speeds(&out).as_slice(), [0]);
        assert_eq!(state.current_slot().speed, 0);
        assert_eq!(state.held_speed(), Some(40));
        assert!(!state.any_loco_moving());

        let out = leave_centre(&mut state, Action::DirectionReverse);
        assert_eq!(directions(&out).as_slice(), [Direction::Reverse]);
        assert_eq!(speeds(&out).as_slice(), [40]);
        assert!(matches!(
            out.first(),
            Some(ClientCommand::SetDirection { .. })
        ));
        assert_eq!(state.held_speed(), None);
        assert_eq!(state.current_slot().speed, 40);
    }

    #[test]
    fn the_encoder_sets_the_held_speed_without_a_command() {
        let mut state = with_lever(40);
        let _ = centre(&mut state);
        let mut out = heapless::Vec::new();
        assert!(state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(state.apply_action(Action::SpeedDown, true, &mut out));
        assert_eq!(state.held_speed(), Some(44));
        state.last_speed_sent_at = None;
        state.flush_pending_speed(&mut out);
        assert!(out.is_empty(), "{out:?}");
        // A second centre event keeps it.
        assert_eq!(speeds(&centre(&mut state)).as_slice(), [0]);
        let out = leave_centre(&mut state, Action::DirectionForward);
        assert_eq!(speeds(&out).as_slice(), [44]);
    }

    #[test]
    fn a_standing_loco_gets_its_speed_with_the_lever_in_the_centre() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        state.set_lever_neutral(true);
        assert!(state.acquire_addr("3", &mut out));
        // The task sends the last direction after an acquire.
        assert!(state.apply_action(Action::DirectionForward, true, &mut out));
        assert!(state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(state.apply_action(Action::DirectionForward, true, &mut out));
        assert!(speeds(&out).is_empty(), "still in the centre");
        assert_eq!(state.held_speed(), Some(4));
        let out = leave_centre(&mut state, Action::DirectionForward);
        assert_eq!(speeds(&out).as_slice(), [4]);
    }

    #[test]
    fn stops_forget_the_held_speed() {
        for stop in [
            Action::EStop,
            Action::EStopCurrentLoco,
            Action::SpeedStopThenToggleDirection,
            Action::SpeedStop,
        ] {
            let mut state = with_lever(40);
            let _ = centre(&mut state);
            let mut out = heapless::Vec::new();
            assert!(state.apply_action(stop, true, &mut out));
            assert_eq!(state.held_speed(), Some(0), "{stop:?}");
            let out = leave_centre(&mut state, Action::DirectionForward);
            assert!(speeds(&out).is_empty(), "{stop:?}: {out:?}");
        }
    }

    #[test]
    fn the_held_speed_is_not_sent_by_a_reconnect_or_kept_for_another_loco() {
        let mut state = with_lever(40);
        let _ = centre(&mut state);
        let mut out = heapless::Vec::new();
        assert!(!state.reacquire_session_locos(&mut out));
        assert_eq!(speeds(&out).as_slice(), [0]);
        assert_eq!(state.held_speed(), Some(40));

        // Another slot and back: the loco stays stopped.
        assert!(state.apply_action(Action::Throttle(2), true, &mut out));
        assert!(state.apply_action(Action::Throttle(1), true, &mut out));
        assert_eq!(state.held_speed(), Some(0));

        // Another loco on the same slot.
        assert!(state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(state.acquire_addr("9", &mut out));
        assert_eq!(state.held_speed(), Some(0));
    }

    #[test]
    fn a_loco_running_since_a_slot_change_only_gets_slower_in_the_centre() {
        let mut state = with_lever(40);
        let mut out = heapless::Vec::new();
        assert!(state.apply_action(Action::Throttle(2), true, &mut out));
        state.set_lever_neutral(true);
        assert!(state.apply_action(Action::Throttle(1), true, &mut out));
        assert_eq!(state.held_speed(), None);
        assert!(!state.apply_action(Action::SpeedUp, true, &mut out));
        assert!(state.apply_action(Action::SpeedDown, true, &mut out));
        assert_eq!(state.current_slot().speed, 36);
    }

    #[test]
    fn late_speed_echoes_do_not_stick() {
        let echo = |speed| ServerEvent::Speed {
            throttle: '0',
            speed,
        };
        let mut state = with_lever(40);
        let mut out = centre(&mut state);
        // The echo of 40 arrives after the 0 was sent, then the echo of 0.
        let _ = state.apply_event(echo(40), &mut out);
        assert_eq!(state.held_speed(), Some(40));
        let _ = state.apply_event(echo(0), &mut out);
        assert_eq!(state.current_slot().speed, 0);
        assert_eq!(state.held_speed(), Some(40));
        // On again: the echo of 0 does not undo the 40 that waits to go out.
        let mut out = heapless::Vec::new();
        state.set_lever_neutral(false);
        assert!(state.apply_action(Action::DirectionForward, true, &mut out));
        let _ = state.apply_event(echo(0), &mut out);
        assert_eq!(state.current_slot().speed, 40);
    }

    /// With a lever the encoder push only stops and other toggles are ignored,
    /// so the loco never runs against the lever.
    #[test]
    fn lever_owns_direction() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        state.set_lever_neutral(false);
        out.clear();
        assert!(state.apply_action(Action::SpeedSet(30), true, &mut out));
        out.clear();
        assert!(state.apply_action(Action::SpeedStopThenToggleDirection, true, &mut out));
        assert_eq!(speeds(&out).as_slice(), [0]);
        assert!(directions(&out).is_empty());
        out.clear();
        assert!(state.apply_action(Action::SpeedStopThenToggleDirection, true, &mut out));
        assert!(directions(&out).is_empty());
        out.clear();
        assert!(!state.apply_action(Action::DirectionToggle, true, &mut out));
        assert!(out.is_empty());
    }

    /// Lever flipped from forward to reverse at speed (centre missed by the
    /// debounce): stop, the new direction, then the same speed.
    #[test]
    fn lever_reversal_at_speed_stops_first() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        state.set_lever_neutral(false);
        state.current_slot_mut().direction = Direction::Forward;
        assert!(state.apply_action(Action::SpeedSet(30), true, &mut out));
        out.clear();
        assert!(state.apply_action(Action::DirectionReverse, true, &mut out));
        assert_eq!(speeds(&out).as_slice(), [0]);
        assert_eq!(directions(&out).as_slice(), [Direction::Reverse]);
        let stop = out
            .iter()
            .position(|c| matches!(c, ClientCommand::SetSpeed { .. }));
        let dir = out
            .iter()
            .position(|c| matches!(c, ClientCommand::SetDirection { .. }));
        assert!(stop.is_some_and(|s| dir.is_some_and(|d| s < d)));
        out.clear();
        state.last_speed_sent_at = None;
        state.flush_pending_speed(&mut out);
        assert_eq!(speeds(&out).as_slice(), [30]);
    }

    /// Boards without a lever keep the toggles.
    #[test]
    fn no_lever_keeps_toggle() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        out.clear();
        assert!(state.apply_action(Action::DirectionToggle, true, &mut out));
        assert_eq!(directions(&out).len(), 1);
    }

    fn roster_entry(name: &str, address: i32, length: char) -> RosterEntry {
        let mut n = ShortText::new();
        let _ = n.push_str(name);
        RosterEntry {
            name: n,
            address,
            length,
        }
    }

    fn consist_addrs(state: &DomainState) -> heapless::Vec<&str, 10> {
        let mut v = heapless::Vec::new();
        for addr in &state.current_slot().consist {
            let _ = v.push(addr.as_str());
        }
        v
    }

    fn has_release(out: &[ClientCommand]) -> bool {
        out.iter()
            .any(|c| matches!(c, ClientCommand::ReleaseThrottle { .. }))
    }

    fn last_add_addr(out: &[ClientCommand]) -> Option<u16> {
        out.iter().rev().find_map(|c| match c {
            ClientCommand::AddLoco { loco, .. } => Some(loco.addr),
            _ => None,
        })
    }

    #[test]
    fn acquire_roster_replaces_current_loco() {
        let mut state = DomainState::new();
        let _ = state.roster.push(roster_entry("Vectron", 8, 'S'));
        let _ = state.roster.push(roster_entry("SM42", 9, 'S'));
        let mut out = heapless::Vec::new();

        assert!(state.acquire_roster(0, &mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S8"]);
        assert!(!has_release(&out));
        assert_eq!(last_add_addr(&out), Some(8));

        out.clear();
        assert!(state.acquire_roster(1, &mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S9"]);
        assert!(has_release(&out));
        assert_eq!(last_add_addr(&out), Some(9));
        let rel = out
            .iter()
            .position(|c| matches!(c, ClientCommand::ReleaseThrottle { .. }));
        let add = out
            .iter()
            .position(|c| matches!(c, ClientCommand::AddLoco { .. }));
        assert!(rel.is_some_and(|r| add.is_some_and(|a| r < a)));
    }

    #[test]
    fn acquire_addr_replaces_current_loco() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();

        assert!(state.acquire_addr("8", &mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S8"]);
        assert!(!has_release(&out));

        out.clear();
        assert!(state.acquire_addr("9", &mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S9"]);
        assert!(has_release(&out));
        assert_eq!(last_add_addr(&out), Some(9));
    }

    #[test]
    fn set_max_throttles_releases_trimmed_slots() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.apply_action(Action::SetMaxThrottles(3), true, &mut out));
        assert_eq!(state.max_throttles, 3);

        state.current = 1;
        assert!(state.acquire_addr("8", &mut out));
        state.current = 2;
        out.clear();
        assert!(state.acquire_addr("9", &mut out));
        assert!(state.throttles[1].has_loco());
        assert!(state.throttles[2].has_loco());

        out.clear();
        assert!(state.apply_action(Action::SetMaxThrottles(1), true, &mut out));
        assert_eq!(state.max_throttles, 1);
        assert_eq!(state.current, 0);
        assert!(!state.throttles[1].has_loco());
        assert!(!state.throttles[2].has_loco());
        let released: heapless::Vec<u8, 4> = {
            let mut v = heapless::Vec::new();
            for c in &out {
                if let ClientCommand::ReleaseThrottle { throttle } = c {
                    let _ = v.push(*throttle);
                }
            }
            v
        };
        assert_eq!(released.as_slice(), &[2, 1]);
    }

    #[test]
    fn speed_multiplier_sets_the_encoder_step() {
        use longfred_proto::action::SpeedMultiplier;
        for (m, speed) in SpeedMultiplier::ALL.into_iter().zip([2, 4, 8, 16, 32]) {
            let mut state = DomainState::new();
            let mut out = heapless::Vec::new();
            assert!(state.acquire_addr("3", &mut out));
            assert!(state.apply_action(Action::SetSpeedMultiplier(m), true, &mut out));
            let _ = state.apply_action(Action::SpeedUp, true, &mut out);
            assert_eq!(state.current_slot().speed, speed, "{m:?}");
            let _ = state.apply_action(Action::SpeedDown, true, &mut out);
            assert_eq!(state.current_slot().speed, 0, "{m:?}");
        }
    }

    // --- Last locomotive (plan fast-boot B6-B10) ---

    use longfred_proto::command::Protocol;

    fn saved_loco(addr: &str) -> SavedLoco {
        let mut a = heapless::String::new();
        let _ = a.push_str(addr);
        SavedLoco {
            throttle: b'0',
            slot: 0,
            addr: a,
        }
    }

    /// Fresh state with one saved locomotive and a live session.
    fn with_saved(addr: &str, protocol: Protocol) -> DomainState {
        let mut state = DomainState::new();
        let mut rec = PersistRecord::default();
        let _ = rec.locos.push(saved_loco(addr));
        state.load_persist(rec);
        state.ensure_session(protocol.caps());
        state
    }

    fn has_speed(out: &[ClientCommand]) -> bool {
        out.iter()
            .any(|c| matches!(c, ClientCommand::SetSpeed { .. }))
    }

    fn has_steal(out: &[ClientCommand]) -> bool {
        out.iter().any(|c| matches!(c, ClientCommand::Steal { .. }))
    }

    fn steal_needed(addr: &str) -> ServerEvent {
        let mut a = LocoAddr::new();
        let _ = a.push_str(addr);
        ServerEvent::StealNeeded {
            throttle: '0',
            addr: a,
            entry: LongText::new(),
        }
    }

    fn address_added(addr: &str) -> ServerEvent {
        let mut a = LocoAddr::new();
        let _ = a.push_str(addr);
        ServerEvent::AddressAdded {
            throttle: '0',
            addr: a,
            entry: LongText::new(),
        }
    }

    #[test]
    fn a_new_pairing_does_not_start_the_locos() {
        let mut state = with_lever(40);
        state.forget_speeds();
        let mut out = heapless::Vec::new();
        assert!(!state.reacquire_session_locos(&mut out));
        assert_eq!(speeds(&out).as_slice(), [0]);
        out.clear();
        state.flush_pending_speed(&mut out);
        assert!(!has_speed(&out));
    }

    #[test]
    fn restore_acquires_the_saved_loco_without_a_speed_command() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S3"]);
        assert_eq!(last_add_addr(&out), Some(3));
        assert!(!has_speed(&out));
        assert!(!has_release(&out));
    }

    #[test]
    fn restore_keeps_the_long_flag_of_low_addresses() {
        let mut state = with_saved("L10", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["L10"]);
        // The stored entry carries the letter too.
        let mut state = DomainState::new();
        state.ensure_session(Protocol::WiThrottle.caps());
        assert!(state.acquire_addr("L10", &mut out));
        let _ = state.loco_to_save(0);
        let saved = state.loco_to_save(2_000);
        assert_eq!(saved.map(|s| s.addr.as_str() == "L10"), Some(true));
    }

    #[test]
    fn restore_reads_old_entries_with_digits_only() {
        for (text, want) in [("3", "S3"), ("1234", "L1234")] {
            let mut state = with_saved(text, Protocol::WiThrottle);
            let mut out = heapless::Vec::new();
            assert!(state.reacquire_session_locos(&mut out));
            assert_eq!(consist_addrs(&state).as_slice(), [want]);
        }
    }

    #[test]
    fn restore_runs_once_per_run() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        let _ = state.release_all(&mut out);
        state.end_session();
        state.ensure_session(Protocol::WiThrottle.caps());
        out.clear();
        assert!(!state.reacquire_session_locos(&mut out));
        assert!(out.is_empty());
        assert!(!state.current_slot_has_loco());
    }

    #[test]
    fn restore_needs_empty_slots() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("8", &mut out));
        out.clear();
        assert!(!state.reacquire_session_locos(&mut out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S8"]);
    }

    #[test]
    fn manual_pick_during_restore_releases_the_throttle() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        out.clear();
        assert!(state.acquire_addr("9", &mut out));
        assert!(has_release(&out));
        assert_eq!(consist_addrs(&state).as_slice(), ["S9"]);
        assert_eq!(last_add_addr(&out), Some(9));
    }

    #[test]
    fn a_busy_restored_loco_asks_instead_of_stealing() {
        // WiThrottle steals by itself for a manual pick.
        let mut state = DomainState::new();
        state.ensure_session(Protocol::WiThrottle.caps());
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        out.clear();
        let _ = state.apply_event(steal_needed("S3"), &mut out);
        assert!(has_steal(&out), "manual pick: automatic steal");

        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        out.clear();
        assert!(state.steal_question_needed('0', "S3"));
        let _ = state.apply_event(steal_needed("S3"), &mut out);
        assert!(!has_steal(&out), "restored: ask first");
        // The operator's decision goes through `steal`.
        let loco = LocoId::parse("S3").unwrap();
        state.steal(0, loco, &mut out);
        assert!(has_steal(&out));
        assert!(!state.steal_question_needed('0', "S3"));
    }

    #[test]
    fn declining_a_restored_loco_empties_the_slot_and_the_question_ends() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        let _ = state.apply_event(steal_needed("S3"), &mut out);
        out.clear();
        state.decline_steal(0, &mut out);
        assert!(has_release(&out));
        assert!(!state.current_slot_has_loco());
        assert!(!state.steal_question_needed('0', "S3"));
    }

    #[test]
    fn the_restore_marker_ends_with_the_acquisition() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        let _ = state.apply_event(address_added("S3"), &mut out);
        assert!(!state.steal_question_needed('0', "S3"));
    }

    #[test]
    fn restore_and_ask_also_on_protocols_without_steal() {
        // No steal capability: nothing to ask, nothing to steal.
        let mut state = with_saved("S3", Protocol::Z21);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        assert!(!state.steal_question_needed('0', "S3"));
        out.clear();
        let _ = state.apply_event(steal_needed("S3"), &mut out);
        assert!(!has_steal(&out));
    }

    #[test]
    fn loconet_restores_through_the_current_slot_from_speed_zero() {
        let mut state = with_saved("L1234", Protocol::LocoNet);
        let mut out = heapless::Vec::new();
        state.acquire_current_for_loconet(Direction::Reverse, &mut out);
        assert_eq!(consist_addrs(&state).as_slice(), ["L1234"]);
        assert_eq!(last_add_addr(&out), Some(1234));
        assert_eq!(speeds(&out).as_slice(), [0]);
        assert_eq!(directions(&out).as_slice(), [Direction::Reverse]);
        assert_eq!(
            out.iter()
                .filter(|c| matches!(c, ClientCommand::AddLoco { .. }))
                .count(),
            1
        );
        assert!(state.steal_needs_confirm(), "LocoNet always asks");
    }

    #[test]
    fn a_loco_acquired_before_the_roster_gets_its_name() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        assert!(state.current_slot().name.is_empty());
        let mut name = ShortText::new();
        let _ = name.push_str("Vectron");
        let _ = state.apply_event(ServerEvent::RosterEntriesCount(1), &mut out);
        let _ = state.apply_event(
            ServerEvent::RosterEntry {
                index: 0,
                name,
                address: 3,
                length: 'S',
            },
            &mut out,
        );
        assert_eq!(state.current_slot().name.as_str(), "Vectron");
    }

    #[test]
    fn the_selection_is_stored_after_two_seconds_without_a_change() {
        let mut state = DomainState::new();
        state.ensure_session(Protocol::WiThrottle.caps());
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        assert!(state.loco_to_save(10_000).is_none());
        assert!(state.loco_to_save(11_999).is_none());
        let saved = state.loco_to_save(12_000).unwrap();
        assert_eq!(saved.addr.as_str(), "S3");
        assert_eq!(saved.throttle, b'0');
        state.loco_saved(&saved);
        assert!(state.loco_to_save(30_000).is_none(), "same address twice");
    }

    #[test]
    fn scrolling_the_list_stores_nothing_until_it_settles() {
        let mut state = DomainState::new();
        state.ensure_session(Protocol::WiThrottle.caps());
        let mut out = heapless::Vec::new();
        for (t, addr) in [(0, "3"), (500, "4"), (1_000, "5"), (1_500, "6")] {
            assert!(state.acquire_addr(addr, &mut out));
            assert!(state.loco_to_save(t).is_none());
        }
        assert!(state.loco_to_save(3_000).is_none());
        let saved = state.loco_to_save(3_500);
        assert_eq!(saved.map(|s| s.addr.as_str() == "S6"), Some(true));
    }

    #[test]
    fn nothing_is_stored_without_a_session_or_during_a_steal_question() {
        let mut state = DomainState::new();
        let mut out = heapless::Vec::new();
        assert!(state.acquire_addr("3", &mut out));
        assert!(state.loco_to_save(0).is_none());
        assert!(state.loco_to_save(5_000).is_none(), "no session");
        state.ensure_session(Protocol::LocoNet.caps());
        let _ = state.apply_event(steal_needed("S3"), &mut out);
        assert!(state.loco_to_save(6_000).is_none(), "question open");
        let _ = state.apply_event(address_added("S3"), &mut out);
        assert!(state.loco_to_save(6_050).is_some());
    }

    #[test]
    fn losing_the_loco_does_not_clear_the_stored_one() {
        let mut state = with_saved("S3", Protocol::WiThrottle);
        let mut out = heapless::Vec::new();
        assert!(state.reacquire_session_locos(&mut out));
        let _ = state.release_all(&mut out);
        state.end_session();
        assert!(state.loco_to_save(60_000).is_none());
        assert_eq!(state.persist.locos.len(), 1);
    }
}
