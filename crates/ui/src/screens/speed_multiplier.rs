//! Encoder step size picker (0.5x … 8x).

use longfred_proto::action::{Action, SpeedMultiplier};

use super::helpers::{
    digit_key, height, list_label_digit, list_star_confirms, page_list, step_list,
};
use crate::context::ScreenCtx;
use crate::intent::Intent;
use crate::nav::{Nav, PageDir, ScreenId, Step};
use crate::screen::{KeyBindings, Screen};
use crate::view::UiView;
use crate::widgets::PagedList;

/// Encoder step size picker (0.5x … 8x).
pub struct SpeedMultiplierScreen {
    list: PagedList,
}

impl SpeedMultiplierScreen {
    const LABELS: [&'static str; SpeedMultiplier::ALL.len()] = {
        let mut labels = [""; SpeedMultiplier::ALL.len()];
        let mut i = 0;
        while i < labels.len() {
            labels[i] = SpeedMultiplier::ALL[i].label();
            i += 1;
        }
        labels
    };

    /// Unnumbered list: a digit or F key picks the value that starts with it
    /// (`0` → 0.5x, `8` → 8x).
    #[must_use]
    pub fn new() -> Self {
        Self {
            list: PagedList::new(false),
        }
    }

    /// Apply the highlighted value and return to the throttle.
    fn confirm(&self, cx: &ScreenCtx<'_>, nav: &mut Nav<'_>) {
        let idx = self.list.global_index(&Self::LABELS, height(cx));
        let Some(&m) = SpeedMultiplier::ALL.get(idx) else {
            return;
        };
        nav.emit(Intent::Action(Action::SetSpeedMultiplier(m)));
        let mut text = heapless::String::<64>::new();
        for part in [cx.s.menu_speed_mult, ": ", m.label()] {
            let _ = text.push_str(part);
        }
        nav.overlay(text.as_str());
        nav.root(ScreenId::Throttle);
    }
}

impl Default for SpeedMultiplierScreen {
    fn default() -> Self {
        Self::new()
    }
}

impl Screen for SpeedMultiplierScreen {
    fn id(&self) -> ScreenId {
        ScreenId::SpeedMultiplier
    }

    fn key_bindings(&self, _cx: &ScreenCtx<'_>) -> KeyBindings {
        KeyBindings::NAVIGATION
    }

    /// Start on the value in use.
    fn on_enter(&mut self, cx: &mut ScreenCtx<'_>, _nav: &mut Nav<'_>) {
        let idx = SpeedMultiplier::ALL
            .iter()
            .position(|m| *m == cx.drive.speed_multiplier)
            .unwrap_or(0);
        self.list.focus_global(idx, &Self::LABELS, height(cx));
    }

    fn view(&self, cx: &ScreenCtx<'_>) -> UiView {
        let mut g = crate::view::GridView::new();
        self.list.draw(
            &mut g,
            Some(cx.s.menu_speed_mult),
            &Self::LABELS,
            height(cx),
        );
        UiView::Grid(g)
    }

    fn on_list_step(&mut self, d: Step, cx: &mut ScreenCtx<'_>, _nav: &mut Nav<'_>) {
        step_list(&mut self.list, d, &Self::LABELS, height(cx));
    }

    fn on_page(&mut self, d: PageDir, cx: &mut ScreenCtx<'_>, _nav: &mut Nav<'_>) {
        page_list(&mut self.list, d, &Self::LABELS, height(cx));
    }

    fn on_digit(&mut self, c: char, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        let Some(d) = digit_key(c) else { return };
        if list_label_digit(&mut self.list, d, &Self::LABELS, height(cx)).is_some() {
            self.confirm(cx, nav);
        }
    }

    fn on_star(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if list_star_confirms(&mut self.list, &Self::LABELS, height(cx)) {
            self.confirm(cx, nav);
        }
    }

    fn on_fn_key(&mut self, k: u8, down: bool, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if down
            && self
                .list
                .select_fn_key(k, &Self::LABELS, height(cx))
                .is_some()
        {
            let _ = self.list.clear_index();
            self.confirm(cx, nav);
        }
    }

    fn on_select(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        let _ = self.list.clear_index();
        self.confirm(cx, nav);
    }

    fn on_cancel(&mut self, _cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if self.list.clear_index() {
            return;
        }
        nav.back();
    }
}
