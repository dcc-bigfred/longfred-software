//! Push buttons on MCU pins (active low, pull-up), shared by every board.

use embassy_time::{Duration, Timer};
use embedded_hal::digital::InputPin;
use embedded_hal_async::digital::Wait;

use crate::board::raw::{ButtonId, RAW_CHANNEL, RawEvent};

/// `EStop` must stay low this long before it counts (002 §5.6: a single ESD
/// spike must not stop the train).
pub const ESTOP_STABLE: Duration = Duration::from_millis(10);
/// Debounce of ordinary push buttons (encoder push).
pub const BUTTON_DEBOUNCE: Duration = Duration::from_millis(50);

/// Report `id` pressed when `pin` stays low for `stable` after a falling
/// edge, and released when it returns high.
pub async fn debounced<P: Wait + InputPin>(mut pin: P, id: ButtonId, stable: Duration) -> ! {
    let tx = RAW_CHANNEL.sender();
    loop {
        let _ = pin.wait_for_falling_edge().await;
        Timer::after(stable).await;
        if pin.is_low().unwrap_or(false) {
            log::info!("input: {id:?} pressed");
            let _ = tx.try_send(RawEvent::Button(id, true));
            let _ = pin.wait_for_high().await;
            log::info!("input: {id:?} released");
            let _ = tx.try_send(RawEvent::Button(id, false));
        }
    }
}

#[cfg(test)]
mod tests {
    use core::convert::Infallible;

    use embassy_futures::select::select;
    use embedded_hal::digital::ErrorType;

    use super::*;

    /// One falling edge, then the pin reads `low_after_edge` and never changes.
    struct OneEdge {
        edge_seen: bool,
        low_after_edge: bool,
    }

    impl ErrorType for OneEdge {
        type Error = Infallible;
    }

    impl InputPin for OneEdge {
        fn is_high(&mut self) -> Result<bool, Infallible> {
            Ok(!self.low_after_edge)
        }
        fn is_low(&mut self) -> Result<bool, Infallible> {
            Ok(self.low_after_edge)
        }
    }

    impl Wait for OneEdge {
        async fn wait_for_high(&mut self) -> Result<(), Infallible> {
            core::future::pending().await
        }
        async fn wait_for_low(&mut self) -> Result<(), Infallible> {
            core::future::pending().await
        }
        async fn wait_for_rising_edge(&mut self) -> Result<(), Infallible> {
            core::future::pending().await
        }
        async fn wait_for_falling_edge(&mut self) -> Result<(), Infallible> {
            if self.edge_seen {
                core::future::pending::<()>().await;
            }
            self.edge_seen = true;
            Ok(())
        }
        async fn wait_for_any_edge(&mut self) -> Result<(), Infallible> {
            self.wait_for_falling_edge().await
        }
    }

    fn run(low_after_edge: bool) -> Option<RawEvent> {
        let pin = OneEdge {
            edge_seen: false,
            low_after_edge,
        };
        embassy_futures::block_on(select(
            debounced(pin, ButtonId::Extra(200), ESTOP_STABLE),
            Timer::after(ESTOP_STABLE * 3),
        ));
        let rx = RAW_CHANNEL.receiver();
        core::iter::from_fn(|| rx.try_receive().ok())
            .find(|e| matches!(e, RawEvent::Button(ButtonId::Extra(200), _)))
    }

    /// One test: both cases share the global `RAW_CHANNEL`.
    #[test]
    fn needs_stable_low() {
        assert_eq!(run(false), None, "spike shorter than the stable time");
        assert_eq!(
            run(true),
            Some(RawEvent::Button(ButtonId::Extra(200), true))
        );
    }
}
