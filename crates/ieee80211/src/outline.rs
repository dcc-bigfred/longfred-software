//! Stack frames of nested futures (`docs/plans/v1b/mem-optimizations.md`
//! S3).
//!
//! The optimiser inlines the `poll` of an awaited `async fn` into the
//! caller's `poll`, so the caller's stack frame holds the temporaries of
//! every child it awaits, also while an unrelated child runs deeper down:
//! FT roaming, SAE, the 4-way handshake and the association were all in one
//! frame of the station SME. [`outlined`] polls a child through a `poll`
//! that is never inlined: the child's temporaries get their own frame, live
//! only while that child is polled. The future itself (its state across
//! `.await`) is stored as before.

use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// `f` with its `poll` in a separate stack frame (see the module).
///
/// A struct, not an `async fn`: the state of an `async fn` keeps the slot of
/// a moved-from argument, so the wrapped future would be stored twice.
pub const fn outlined<F: Future>(f: F) -> Outlined<F> {
    Outlined(f)
}

/// Future of [`outlined`].
pub struct Outlined<F>(F);

impl<F: Future> Future for Outlined<F> {
    type Output = F::Output;

    #[inline(never)]
    fn poll(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<F::Output> {
        // Structural pinning of the only field (no safe projection without
        // a macro crate).
        #[allow(unsafe_code)]
        // SAFETY: `Outlined` never moves `F` out of a pinned `Self`, has no
        // `Drop` and is `Unpin` only when `F` is (auto trait).
        let f = unsafe { self.map_unchecked_mut(|s| &mut s.0) };
        f.poll(cx)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn outlined_returns_the_output() {
        let r = embassy_futures::block_on(outlined(async { 6 * 7 }));
        assert_eq!(r, 42);
    }
}
