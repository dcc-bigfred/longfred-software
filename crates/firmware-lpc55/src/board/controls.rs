//! Encoder on MCU pins with PINT (plan v1b §6.4). The encoder push and `EStop`
//! use the shared debounced button (`longfred_app::input::buttons`).
//!
//! Pins (002 §3.5 + D19): `ENC_A` `PIO1_7`, `ENC_B` `PIO0_17`, `ENC_SW` `PIO0_28`
//! (WAKEUP), `EStop` `PIO1_4`. Internal pull-ups: the board has none on the
//! encoder lines (1 k / 10 nF filter only); `ENC_SW` also gets the external
//! pull-up required for deep power-down (§17).

use embassy_futures::select::select;
use embassy_nxp::gpio::{Input, Level};
use longfred_app::board::raw::{ButtonId, RAW_CHANNEL, RawEvent};
use longfred_app::input::buttons::{BUTTON_DEBOUNCE, ESTOP_STABLE, debounced};
use longfred_app::input::quadrature::QuadratureDecoder;

use super::eh::EhInput;

fn high(pin: &Input<'_>) -> bool {
    pin.read() == Level::High
}

/// Quadrature decoding on PINT edges of both lines (2 of the 8 PINT channels).
#[embassy_executor::task]
pub async fn encoder_task(mut a: Input<'static>, mut b: Input<'static>) {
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
