//! Encoder on MCU pins with PINT (plan v1b §6.4). The encoder push and `EStop`
//! use the shared debounced button (`longfred_app::input::buttons`).
//!
//! Pins (002 §3.5 + D19): `ENC_A` `PIO1_7`, `ENC_B` `PIO0_17`, `ENC_SW` `PIO0_28`
//! (WAKEUP), `EStop` `PIO1_4`. `ENC_A` and `ENC_B` have 2.2 k pull-ups (R85, R86)
//! fed from `ENC_PU` `PIO0_1`: the EC11E contacts need at least 1 mA. The pin is
//! high while the firmware runs and tri-stated in deep power-down, so a detent
//! with both contacts closed does not drain the battery (D-022). `ENC_SW` has the
//! external pull-up required for deep power-down (§17).

use embassy_futures::select::select;
use embassy_nxp::gpio::{Input, Level, Output};
use longfred_app::board::raw::{ButtonId, RAW_CHANNEL, RawEvent};
use longfred_app::input::buttons::{BUTTON_DEBOUNCE, ESTOP_STABLE, debounced};
use longfred_app::input::quadrature::QuadratureDecoder;

use super::eh::EhInput;

fn high(pin: &Input<'_>) -> bool {
    pin.read() == Level::High
}

/// Quadrature decoding on PINT edges of both lines (2 of the 8 PINT channels).
///
/// The task owns `pull_up_supply` (`ENC_PU`): the contacts have their pull-ups
/// for as long as somebody reads them.
#[embassy_executor::task]
pub async fn encoder_task(
    mut pull_up_supply: Output<'static>,
    mut a: Input<'static>,
    mut b: Input<'static>,
) {
    pull_up_supply.set_high();
    let tx = RAW_CHANNEL.sender();
    let steps = super::DESCRIPTOR.encoder_detent_steps;
    let mut decoder = QuadratureDecoder::new(high(&a), high(&b), steps);
    loop {
        let _ = select(a.wait_for_any_edge(), b.wait_for_any_edge()).await;
        if let Some(delta) = decoder.update(high(&a), high(&b)) {
            let _ = tx.try_send(RawEvent::Encoder(delta));
        }
    }
}

/// Encoder push.
#[embassy_executor::task]
pub async fn encoder_button_task(pin: Input<'static>) {
    debounced(EhInput(pin), ButtonId::EncoderButton, BUTTON_DEBOUNCE).await;
}

/// `EStop` on its own MCU pin (the expander branch is a redundant second path).
#[embassy_executor::task]
pub async fn estop_task(pin: Input<'static>) {
    debounced(EhInput(pin), ButtonId::EStop, ESTOP_STABLE).await;
}
