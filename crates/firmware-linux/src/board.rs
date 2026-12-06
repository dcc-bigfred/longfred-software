//! The boards the emulator can be: what `longfred-app` is told about them
//! and how the modelled PCB is wired.

use longfred_app::board::descriptor::{LAYOUT_128X64, VariantDescriptor};
use longfred_app::board::surfaces::{
    LONGFRED_V1A_REV1_TCA9555, LONGFRED_V1A_REV2_TCA9555, markwtech,
};
use longfred_app::input::quadrature::HALF_CYCLE_STEPS;
use longfred_app::input::tca9555::PinMap;
use longfred_app::ui::panel::PanelProfile;

use crate::controls::{Control, Controls};
use crate::hw::Hw;
use crate::hw::wiring::Revision;
use crate::panel::{self, Hit, Layout};

/// Capabilities shared by both revisions of LongFred v1a.
const fn v1a(id: &'static str, name: &'static str) -> VariantDescriptor {
    VariantDescriptor {
        id,
        name,
        mcu: "linux",
        display: Some(LAYOUT_128X64),
        has_expanders: true,
        has_encoder: true,
        has_keypad: false,
        has_pot: false,
        auto_pair_when_unconfigured: false,
        encoder_detent_steps: HALF_CYCLE_STEPS,
    }
}

static REV1: VariantDescriptor = v1a("longfred-v1a-rev1", "LongFred v1a rev1");
static REV2: VariantDescriptor = v1a("longfred-v1a-rev2", "LongFred v1a rev2");

/// How the buttons of a board reach the MCU.
pub enum Inputs {
    /// Two TCA9555 expanders on I²C and an INT line (LongFred v1a).
    Expanders {
        /// Pin map the firmware of this board is built with.
        map: &'static [PinMap],
        revision: Revision,
    },
    /// Every button on its own MCU pin (MarkWTech); no expanders.
    Pins,
}

/// Which keys of the computer keyboard press what.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum KeyMap {
    LongFred,
    Markwtech,
}

pub struct Board {
    /// What `--board` takes.
    pub id: &'static str,
    pub descriptor: &'static VariantDescriptor,
    pub inputs: Inputs,
    pub keys: KeyMap,
    /// Controller settings of the OLED module.
    pub profile: PanelProfile,
    /// The front of the handset in the window.
    pub layout: &'static Layout,
}

impl Board {
    /// The modelled chips of this board.
    pub fn hw(&self, usb: bool, battery: u8) -> Hw {
        match self.inputs {
            Inputs::Expanders { revision, .. } => Hw::new(revision, usb, battery),
            Inputs::Pins => Hw::without_expanders(usb, battery),
        }
    }

    /// The buttons of this board on top of `hw`.
    pub fn controls(&self, hw: &'static Hw) -> Controls {
        Controls::new(hw, matches!(self.inputs, Inputs::Pins))
    }

    /// The SGM41511 charger is on the I²C bus. MarkWTech's TinyC6 charges
    /// the cell by itself and only shows USB on a pin.
    pub const fn has_charger_chip(&self) -> bool {
        matches!(self.inputs, Inputs::Expanders { .. })
    }

    /// The pin map of the expanders; empty on a board without them.
    #[cfg(test)]
    pub const fn expander_map(&self) -> &'static [PinMap] {
        match self.inputs {
            Inputs::Expanders { map, .. } => map,
            Inputs::Pins => &[],
        }
    }

    /// The three-position direction lever is fitted.
    pub fn has_lever(&self) -> bool {
        self.layout
            .items
            .iter()
            .any(|i| matches!(i.hit, Some(Hit::Lever(_))))
    }

    /// Whether the handset has `control`.
    pub fn has(&self, control: Control) -> bool {
        control == Control::EncoderButton
            || self
                .layout
                .items
                .iter()
                .any(|i| i.hit == Some(Hit::Control(control)))
    }
}

pub static BOARDS: [Board; 3] = [
    Board {
        id: "longfred-v1a-rev1",
        descriptor: &REV1,
        inputs: Inputs::Expanders {
            map: &LONGFRED_V1A_REV1_TCA9555,
            revision: Revision::Rev1,
        },
        keys: KeyMap::LongFred,
        profile: PanelProfile::InternalPump,
        layout: &panel::V1A,
    },
    Board {
        id: "longfred-v1a-rev2",
        descriptor: &REV2,
        inputs: Inputs::Expanders {
            map: &LONGFRED_V1A_REV2_TCA9555,
            revision: Revision::Rev2,
        },
        keys: KeyMap::LongFred,
        profile: PanelProfile::InternalPump,
        layout: &panel::V1A,
    },
    Board {
        id: "markwtech-v1-1",
        descriptor: &markwtech::DESCRIPTOR,
        inputs: Inputs::Pins,
        keys: KeyMap::Markwtech,
        // SSD1309 module, as `PANEL_PROFILE` of the ESP variant.
        profile: PanelProfile::Classic,
        layout: &panel::MARKWTECH,
    },
];

/// Board of `--board`.
pub fn by_id(id: &str) -> Option<&'static Board> {
    BOARDS.iter().find(|b| b.id == id)
}

/// Ids for the command line help.
pub fn ids() -> impl Iterator<Item = &'static str> {
    BOARDS.iter().map(|b| b.id)
}

/// The default board.
pub fn default_id() -> &'static str {
    BOARDS[0].id
}
