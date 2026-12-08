//! Function key to DCC function mapping and encoder options.

use longfred_proto::input_map::FN_LOGICAL_KEYS;

use crate::domain::actions::Action;

/// DCC function number for each logical Fn key (F0..F8, then the Shift1 and
/// Shift2 layers: [`FN_LOGICAL_KEYS`] entries).
pub const FN_TO_DCC: [u8; FN_LOGICAL_KEYS] = {
    let mut table = [0; FN_LOGICAL_KEYS];
    let mut key = 0u8;
    while (key as usize) < FN_LOGICAL_KEYS {
        table[key as usize] = key;
        key += 1;
    }
    table
};

pub const ENCODER_BUTTON_ACTION: Action = Action::SpeedStopThenToggleDirection;
pub const TOGGLE_DIRECTION_WHEN_STATIONARY: bool = true;
pub const ENCODER_CLOCKWISE_INCREASES_SPEED: bool = false;
pub const ENCODER_INVERT_WHEN_REVERSED: bool = false;

pub const HASH_SHOWS_FUNCTIONS_INSTEAD_OF_KEY_DEFS: bool = false;

/// Default number of active throttles (max = sizes::MAX_THROTTLES).
pub const DEFAULT_THROTTLES: usize = 2;

pub const SPEED_STEP: u8 = 4;
pub const SPEED_STEP_MULTIPLIER: u8 = 3;
pub const SPEED_STEP_ADDITIONAL_MULTIPLIER: u8 = 2;

pub const DEAD_MAN_SWITCH_ENABLED: bool = true;
pub const DEFAULT_HEARTBEAT_PERIOD_S: u32 = 10;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_logical_fn_key_has_its_own_function() {
        assert_eq!(FN_TO_DCC.len(), 27);
        for (key, &dcc) in FN_TO_DCC.iter().enumerate() {
            assert_eq!(usize::from(dcc), key);
        }
    }
}
