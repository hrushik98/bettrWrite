//! Which app a window belongs to.

use anyhow::Result;
use x11rb::connection::Connection;
use x11rb::protocol::res::{ClientIdMask, ClientIdSpec, ConnectionExt as _};
use x11rb::protocol::xproto::{AtomEnum, ConnectionExt as _, MapState, Window};

use super::X11;

impl X11 {
    /// Whether one program created both windows.
    pub(super) fn same_app(&self, a: Window, b: Window) -> Result<bool> {
        if self.client(a) == self.client(b) {
            return Ok(true);
        }
        // Some programs open several connections
        let pid = self.pid(a)?;
        Ok(pid.is_some() && pid == self.pid(b)?)
    }

    /// Whether the program that created `window` has windows the user works in. Clipboard
    /// managers and command line tools like xclip don't.
    pub(super) fn has_app_window(&self, window: Window) -> Result<bool> {
        for other in self.app_windows()? {
            if self.same_app(window, other)? {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// The X server gives each connection its own range of ids.
    fn client(&self, window: Window) -> u32 {
        window & !self.conn.setup().resource_id_mask
    }

    /// The process id as the X server sees it. Unlike `_NET_WM_PID` this is also there for
    /// invisible windows, and right for programs in containers.
    fn pid(&self, window: Window) -> Result<Option<u32>> {
        let spec = ClientIdSpec {
            client: window,
            mask: ClientIdMask::LOCAL_CLIENT_PID,
        };
        // Fails if the server lacks the extension, or the window's program has exited
        let Ok(cookie) = self.conn.res_query_client_ids(&[spec]) else {
            return Ok(None);
        };
        let Ok(reply) = cookie.reply() else {
            return Ok(None);
        };
        let pid = reply.ids.first().and_then(|id| id.value.first());
        Ok(pid.copied().filter(|&pid| pid != 0))
    }

    fn app_windows(&self) -> Result<Vec<Window>> {
        if self.ewmh_active_window()?.is_none() {
            // No proper window manager, so nothing better than what is visible
            let children = self.conn.query_tree(self.root)?.reply()?.children;
            return Ok(children
                .into_iter()
                .filter(|&window| {
                    let cookie = self.conn.get_window_attributes(window).ok();
                    let attributes = cookie.and_then(|cookie| cookie.reply().ok());
                    attributes.is_some_and(|a| a.map_state == MapState::VIEWABLE)
                })
                .collect());
        }
        let list = self.atoms._NET_CLIENT_LIST;
        let list = self
            .conn
            .get_property(false, self.root, list, AtomEnum::WINDOW, 0, u32::MAX / 4)?
            .reply()?;
        let mut windows: Vec<Window> = list.value32().into_iter().flatten().collect();
        // Panels and desktops may include a clipboard manager
        let not_apps = [
            self.atoms._NET_WM_WINDOW_TYPE_DOCK,
            self.atoms._NET_WM_WINDOW_TYPE_DESKTOP,
        ];
        let type_ = self.atoms._NET_WM_WINDOW_TYPE;
        windows.retain(|&window| {
            let cookie = self
                .conn
                .get_property(false, window, type_, AtomEnum::ATOM, 0, 32);
            let reply = cookie.ok().and_then(|cookie| cookie.reply().ok());
            !reply.is_some_and(|reply| {
                let mut types = reply.value32().into_iter().flatten();
                types.any(|type_| not_apps.contains(&type_))
            })
        });
        Ok(windows)
    }
}
