//! A digital line and the MCU pin that reads it.
//!
//! Lines are set from other threads (window, script) and read by embassy
//! tasks, so the state sits behind a mutex and wakes every waiting task.

use core::convert::Infallible;
use core::future::poll_fn;
use core::task::Poll;
use std::sync::{Condvar, Mutex};

use embassy_sync::waitqueue::MultiWakerRegistration;
use embedded_hal::digital::{ErrorType, InputPin};
use embedded_hal_async::digital::Wait;

/// Tasks that wait on one line at the same time (button debouncer and the
/// sleep task both watch the encoder button).
const WAITERS: usize = 4;

struct State {
    high: bool,
    /// Edge counters: a waiter sees an edge when its counter moved since the
    /// call, even if the line is back by the time the task runs.
    falls: u32,
    rises: u32,
    wakers: MultiWakerRegistration<WAITERS>,
}

/// One wire. Pulled up, so `true` is the idle level.
pub struct Line(Mutex<State>, Condvar);

impl Line {
    pub const fn new(high: bool) -> Self {
        Self(
            Mutex::new(State {
                high,
                falls: 0,
                rises: 0,
                wakers: MultiWakerRegistration::new(),
            }),
            Condvar::new(),
        )
    }

    fn with<R>(&self, f: impl FnOnce(&mut State) -> R) -> R {
        // A panic while holding the lock ends the process (panic hook).
        f(&mut self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner))
    }

    pub fn set(&self, high: bool) {
        self.with(|s| {
            if s.high == high {
                return;
            }
            s.high = high;
            if high {
                s.rises = s.rises.wrapping_add(1);
            } else {
                s.falls = s.falls.wrapping_add(1);
            }
            s.wakers.wake();
        });
        self.1.notify_all();
    }

    /// Block the calling thread until the line is low. For the sleeping MCU:
    /// it stops every task, so no future may wait for it.
    pub fn block_until_low(&self) {
        let guard = self
            .0
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        drop(
            self.1
                .wait_while(guard, |s| s.high)
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        );
    }

    pub fn is_high(&self) -> bool {
        self.with(|s| s.high)
    }
}

/// MCU input on a [`Line`].
#[derive(Clone, Copy)]
pub struct FakePin(&'static Line);

impl FakePin {
    pub const fn new(line: &'static Line) -> Self {
        Self(line)
    }

    async fn until(&self, ready: impl Fn(&State) -> bool) {
        poll_fn(|cx| {
            self.0.with(|s| {
                if ready(s) {
                    Poll::Ready(())
                } else {
                    s.wakers.register(cx.waker());
                    Poll::Pending
                }
            })
        })
        .await;
    }
}

impl ErrorType for FakePin {
    type Error = Infallible;
}

impl InputPin for FakePin {
    fn is_high(&mut self) -> Result<bool, Infallible> {
        Ok(self.0.is_high())
    }

    fn is_low(&mut self) -> Result<bool, Infallible> {
        Ok(!self.0.is_high())
    }
}

impl Wait for FakePin {
    async fn wait_for_high(&mut self) -> Result<(), Infallible> {
        self.until(|s| s.high).await;
        Ok(())
    }

    async fn wait_for_low(&mut self) -> Result<(), Infallible> {
        self.until(|s| !s.high).await;
        Ok(())
    }

    async fn wait_for_rising_edge(&mut self) -> Result<(), Infallible> {
        let seen = self.0.with(|s| s.rises);
        self.until(|s| s.rises != seen).await;
        Ok(())
    }

    async fn wait_for_falling_edge(&mut self) -> Result<(), Infallible> {
        let seen = self.0.with(|s| s.falls);
        self.until(|s| s.falls != seen).await;
        Ok(())
    }

    async fn wait_for_any_edge(&mut self) -> Result<(), Infallible> {
        let seen = self.0.with(|s| (s.falls, s.rises));
        self.until(|s| (s.falls, s.rises) != seen).await;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use embassy_futures::block_on;
    use embassy_futures::select::{Either, select};
    use embassy_time::{Duration, Timer};

    use super::*;

    fn leak(high: bool) -> &'static Line {
        Box::leak(Box::new(Line::new(high)))
    }

    #[test]
    fn levels_follow_the_line() {
        let line = leak(true);
        let mut pin = FakePin::new(line);
        assert_eq!(pin.is_high(), Ok(true));
        line.set(false);
        assert_eq!(pin.is_low(), Ok(true));
    }

    #[test]
    fn a_falling_edge_is_seen_once_it_happens() {
        let line = leak(true);
        let mut pin = FakePin::new(line);
        // No edge yet: the wait does not resolve.
        let r = block_on(select(
            pin.wait_for_falling_edge(),
            Timer::after(Duration::from_millis(20)),
        ));
        assert!(matches!(r, Either::Second(())));
        let mut waiting = FakePin::new(line);
        let t = std::thread::spawn(move || {
            std::thread::sleep(std::time::Duration::from_millis(30));
            line.set(false);
        });
        assert_eq!(block_on(waiting.wait_for_falling_edge()), Ok(()));
        assert!(t.join().is_ok());
        assert!(!line.is_high());
    }

    #[test]
    fn a_level_wait_returns_at_once_when_it_already_holds() {
        let line = leak(false);
        let mut pin = FakePin::new(line);
        assert_eq!(block_on(pin.wait_for_low()), Ok(()));
    }
}
