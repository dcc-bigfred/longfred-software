//! Actions assigned to keys/buttons (shared by domain reducer and UI intents).

/// How much one encoder step changes the speed.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum SpeedMultiplier {
    Half,
    #[default]
    X1,
    X2,
    X4,
    X8,
}

impl SpeedMultiplier {
    /// Every choice, smallest first.
    pub const ALL: [Self; 5] = [Self::Half, Self::X1, Self::X2, Self::X4, Self::X8];

    /// Stored value: position in [`Self::ALL`].
    #[must_use]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    /// Inverse of [`Self::as_u8`].
    #[must_use]
    pub fn from_u8(v: u8) -> Option<Self> {
        Self::ALL.get(usize::from(v)).copied()
    }

    /// Text on the display; each starts with its own digit.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Half => "0.5x",
            Self::X1 => "1x",
            Self::X2 => "2x",
            Self::X4 => "4x",
            Self::X8 => "8x",
        }
    }

    /// `step` scaled, at least 1.
    #[must_use]
    pub const fn apply(self, step: u8) -> u8 {
        let scaled = match self {
            Self::Half => step / 2,
            Self::X1 => step,
            Self::X2 => step.saturating_mul(2),
            Self::X4 => step.saturating_mul(4),
            Self::X8 => step.saturating_mul(8),
        };
        if scaled == 0 { 1 } else { scaled }
    }
}

/// Command issued by a key, menu item, or screen.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    /// Do nothing (FUNCTION_NULL).
    None,

    /// DCC function 0-31 (FUNCTION_0..FUNCTION_31).
    Function(u8),

    SpeedStop,
    /// Direction lever moved to the centre: send speed 0, remember the speed.
    LeverCentre,
    SpeedUp,
    SpeedDown,
    SpeedUpFast,
    SpeedDownFast,
    /// Size of one encoder step.
    SetSpeedMultiplier(SpeedMultiplier),
    /// Stop if moving, otherwise toggle direction.
    SpeedStopThenToggleDirection,

    /// Set throttle speed 0..=126 from an analog pot.
    SpeedSet(u8),

    EStop,
    EStopCurrentLoco,

    DirectionToggle,
    DirectionForward,
    DirectionReverse,

    /// Set the number of active throttle slots (`1..=MAX_THROTTLES`).
    SetMaxThrottles(u8),

    ShowHideBattery,
    Sleep,

    NextThrottle,
    /// Switch to throttle 1-9 (THROTTLE_1..THROTTLE_9).
    Throttle(u8),

    /// User command 1-7 (CUSTOM_1..CUSTOM_7).
    Custom(u8),
}

impl Action {
    /// Whether the action affects a loco (equivalent of "value < 500" in actions.h).
    pub const fn is_loco_action(self) -> bool {
        !matches!(
            self,
            Action::None
                | Action::ShowHideBattery
                | Action::Sleep
                | Action::NextThrottle
                | Action::Throttle(_)
                | Action::SetMaxThrottles(_)
                | Action::Custom(_)
        )
    }
}

#[cfg(test)]
mod tests {
    use super::SpeedMultiplier;

    #[test]
    fn speed_multiplier_stored_values() {
        for (v, m) in (0..).zip(SpeedMultiplier::ALL) {
            assert_eq!(m.as_u8(), v);
            assert_eq!(SpeedMultiplier::from_u8(v), Some(m));
        }
        assert_eq!(SpeedMultiplier::from_u8(5), None);
    }

    #[test]
    fn speed_multiplier_scales_the_step() {
        let steps = SpeedMultiplier::ALL.map(|m| m.apply(4));
        assert_eq!(steps, [2, 4, 8, 16, 32]);
        assert_eq!(SpeedMultiplier::Half.apply(1), 1, "never a dead encoder");
        assert_eq!(SpeedMultiplier::X8.apply(200), u8::MAX);
    }
}
