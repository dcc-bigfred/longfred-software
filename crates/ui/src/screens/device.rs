//! Device name and identity.

use crate::context::ScreenCtx;
use crate::nav::{Nav, ScreenId};
use crate::screen::Screen;
use crate::view::{Line, UiView};

/// Digits of the UUID that are shown: enough to tell handsets apart, and the same
/// ones `BigFred` adds to the name of a handset.
const SHOWN_UUID_DIGITS: usize = 8;

/// Device name and the start of its UUID; OK edits the name.
#[derive(Default)]
pub struct DeviceScreen;

impl DeviceScreen {
    /// Name, identity and one action.
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

impl Screen for DeviceScreen {
    fn id(&self) -> ScreenId {
        ScreenId::Device
    }

    /// Copy persist into the session draft.
    fn on_enter(&mut self, cx: &mut ScreenCtx<'_>, _nav: &mut Nav<'_>) {
        cx.session.device = cx.drive.persist.device.clone();
    }

    fn view(&self, cx: &ScreenCtx<'_>) -> UiView {
        let mut g = crate::view::GridView::new();
        g.set(0, cx.s.msg_device, false);
        let mut name_line = Line::new();
        let _ = name_line.push_str(cx.s.msg_device_name);
        let _ = name_line.push(' ');
        let _ = name_line.push_str(cx.session.device.name.as_str());
        g.set(1, name_line.as_str(), false);
        let mut id_line = Line::new();
        let _ = id_line.push_str(cx.s.msg_device_id);
        let _ = id_line.push(' ');
        let uuid = cx.session.device.uuid.to_text();
        let _ = id_line.push_str(uuid.get(..SHOWN_UUID_DIGITS).unwrap_or_default());
        g.set(2, id_line.as_str(), false);
        g.set(3, cx.s.msg_device_name_edit, true);
        g.set(5, cx.s.hint_device, false);
        UiView::Grid(g)
    }

    /// Replace with the name editor (Back → Extras).
    fn on_select(&mut self, _cx: &mut ScreenCtx<'_>, nav: &mut Nav<'_>) {
        nav.replace(ScreenId::DeviceNameEdit);
    }
}
