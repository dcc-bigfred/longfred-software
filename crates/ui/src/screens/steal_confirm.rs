//! Confirm taking over a locomotive owned by another throttle (LocoNet, plan v1b D11).
//!
//! Opened by [`crate::intent::AppEvent::StealRequested`]; the request waits in
//! [`crate::session::UiSession::pending_steal`].

use super::helpers::set_list_hint;
use crate::context::ScreenCtx;
use crate::intent::Intent;
use crate::nav::{Nav, ScreenId};
use crate::screen::Screen;
use crate::view::UiView;

/// "Loco in use — take over?" with Menu = yes, Back = no.
pub struct StealConfirmScreen;

impl StealConfirmScreen {
    fn confirm(cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if let Some((throttle, loco)) = cx.session.pending_steal.take() {
            nav.emit(Intent::Steal { throttle, loco });
        }
        nav.root(ScreenId::Throttle);
    }

    fn decline(cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if let Some((throttle, _)) = cx.session.pending_steal.take() {
            nav.emit(Intent::StealDecline { throttle });
        }
        nav.root(ScreenId::Throttle);
    }
}

impl Screen for StealConfirmScreen {
    fn id(&self) -> ScreenId {
        ScreenId::StealConfirm
    }

    /// Nothing to confirm (request already answered): back to driving.
    fn on_enter(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        if cx.session.pending_steal.is_none() {
            nav.root(ScreenId::Throttle);
        }
    }

    /// Title, address, question.
    fn view(&self, cx: &ScreenCtx<'_>) -> UiView {
        let mut g = crate::view::GridView::new();
        g.set(0, cx.s.steal_title, false);
        if let Some((_, loco)) = cx.session.pending_steal {
            g.set(1, loco.to_wire().as_str(), false);
        }
        g.set(2, cx.s.steal_question, false);
        set_list_hint(&mut g, cx, cx.s.hint_steal);
        UiView::Grid(g)
    }

    /// Menu takes the loco over.
    fn on_menu_key(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        Self::confirm(cx, nav);
    }

    /// OK takes the loco over.
    fn on_select(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        Self::confirm(cx, nav);
    }

    /// Back leaves the slot empty.
    fn on_cancel(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        Self::decline(cx, nav);
    }

    /// Stop behaves like Back (never takes a loco over by accident).
    fn on_stop(&mut self, cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        Self::decline(cx, nav);
    }
}
