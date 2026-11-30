//! Encoder, encoder push and `EStop` on MCU pins with PINT (plan v1b §6.3, §6.4).
//!
//! Pins (002 §3.5 + D19): `ENC_A` `PIO1_7`, `ENC_B` `PIO0_17`, `ENC_SW` `PIO0_28`
//! (WAKEUP), `EStop` `PIO1_4`. Internal pull-ups: the board has none on the
//! encoder lines (1 k / 10 nF filter only); `ENC_SW` also gets the external
//! pull-up required for deep power-down (§17).

use embassy_futures::select::select;
use embassy_nxp::gpio::{Input, Level};
use embassy_time::{Duration, Timer};
use longfred_app::board::raw::{ButtonId, RAW_CHANNEL, RawEvent};
use longfred_app::input::quadrature::QuadratureDecoder;

/// `EStop` must stay low this long before it counts (002 §5.6: a single ESD
/// spike must not stop the train).
const ESTOP_STABLE: Duration = Duration::from_millis(10);
/// Encoder push debounce.
const BUTTON_DEBOUNCE: Duration = Duration::from_millis(50);

fn high(pin: &Input<'_>) -> bool {
    pin.read() == Level::High
}

/// Quadrature decoding on PINT edges of both lines (2 of the 8 PINT channels).
#[embassy_executor::task]
pub async fn encoder_task(mut a: Input<'static>, mut b: Input<'static>) {
    let tx = RAW_CHANNEL.sender();
    let mut decoder = QuadratureDecoder::new(high(&a), high(&b));
    loop {
        let _ = select(a.wait_for_any_edge(), b.wait_for_any_edge()).await;
        if let Some(delta) = decoder.update(high(&a), high(&b)) {
            let _ = tx.try_send(RawEvent::Encoder(delta));
        }
    }
}

/// Active-low push button with debounce, reported as `id`.
async fn button_loop(pin: &mut Input<'static>, id: ButtonId, stable: Duration) -> ! {
    let tx = RAW_CHANNEL.sender();
    loop {
        let _ = pin.wait_for_falling_edge().await;
        Timer::after(stable).await;
        if !high(pin) {
            let _ = tx.try_send(RawEvent::Button(id, true));
            let _ = pin.wait_for_high().await;
            let _ = tx.try_send(RawEvent::Button(id, false));
        }
    }
}

/// Encoder push.
#[embassy_executor::task]
pub async fn encoder_button_task(mut pin: Input<'static>) {
    button_loop(&mut pin, ButtonId::EncoderButton, BUTTON_DEBOUNCE).await;
}

/// `EStop` on its own MCU pin (the expander branch is a redundant second path).
#[embassy_executor::task]
pub async fn estop_task(mut pin: Input<'static>) {
    button_loop(&mut pin, ButtonId::EStop, ESTOP_STABLE).await;
}
