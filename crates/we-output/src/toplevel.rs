//! `zwlr_foreign_toplevel_management_v1`: which toplevel windows are fullscreen on which output,
//! so wallpapers hidden behind them can stop rendering.

use crate::App;
use smithay_client_toolkit::reexports::{
    client::{event_created_child, protocol::wl_output::WlOutput, Connection, Dispatch, Proxy, QueueHandle},
    protocols_wlr::foreign_toplevel::v1::client::{
        zwlr_foreign_toplevel_handle_v1::{self as handle, ZwlrForeignToplevelHandleV1},
        zwlr_foreign_toplevel_manager_v1::{self as manager, ZwlrForeignToplevelManagerV1},
    },
};
use std::collections::HashMap;

#[derive(Default, Debug)]
struct Toplevel {
    app_id: String,
    fullscreen: bool,
    activated: bool,
    minimized: bool,
    outputs: Vec<WlOutput>,
}

/// Fullscreen-window tracking; `dirty` is set whenever the answer to [`Toplevels::covers`] may have changed.
#[derive(Default)]
pub(crate) struct Toplevels {
    list: HashMap<u32, Toplevel>,
    pub(crate) dirty: bool,
    pub(crate) bound: bool,
}

impl Toplevels {
    /// Whether a fullscreen window covers `output` (`None`: any output). `only_active` requires the window to have focus;
    /// windows whose app id is in `ignore` and minimized windows never count.
    pub(crate) fn covers(&self, output: Option<&WlOutput>, only_active: bool, ignore: &[String]) -> bool {
        self.list.values().any(|t| {
            t.fullscreen
                && !t.minimized
                && (!only_active || t.activated)
                && !ignore.iter().any(|a| t.app_id.contains(a.as_str()))
                // a compositor that reports no output for the window: assume it may cover every one
                && (t.outputs.is_empty() || output.is_none_or(|o| t.outputs.contains(o)))
        })
    }
}

impl Dispatch<ZwlrForeignToplevelManagerV1, (), App> for App {
    fn event(state: &mut App, _: &ZwlrForeignToplevelManagerV1, event: manager::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        if let manager::Event::Toplevel { toplevel } = event {
            state.toplevels.list.insert(toplevel.id().protocol_id(), Toplevel::default());
        }
    }
    event_created_child!(App, ZwlrForeignToplevelManagerV1, [
        manager::EVT_TOPLEVEL_OPCODE => (ZwlrForeignToplevelHandleV1, ()),
    ]);
}

impl Dispatch<ZwlrForeignToplevelHandleV1, (), App> for App {
    fn event(state: &mut App, h: &ZwlrForeignToplevelHandleV1, event: handle::Event, _: &(), _: &Connection, _: &QueueHandle<App>) {
        let id = h.id().protocol_id();
        let tl = &mut state.toplevels;
        if state.debug_toplevels {
            eprintln!("toplevel {id}: {event:?}");
        }
        match event {
            handle::Event::AppId { app_id } => {
                tl.list.entry(id).or_default().app_id = app_id;
            }
            handle::Event::State { state: bytes } => {
                let t = tl.list.entry(id).or_default();
                let flags: Vec<u32> = bytes.as_chunks::<4>().0.iter().map(|c| u32::from_ne_bytes(*c)).collect();
                t.minimized = flags.contains(&(handle::State::Minimized as u32));
                t.activated = flags.contains(&(handle::State::Activated as u32));
                t.fullscreen = flags.contains(&(handle::State::Fullscreen as u32));
            }
            handle::Event::OutputEnter { output } => tl.list.entry(id).or_default().outputs.push(output),
            handle::Event::OutputLeave { output } => tl.list.entry(id).or_default().outputs.retain(|o| o != &output),
            handle::Event::Done => tl.dirty = true,
            handle::Event::Closed => {
                tl.list.remove(&id);
                tl.dirty = true;
                h.destroy();
            }
            _ => {}
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tl(app_id: &str, fullscreen: bool, activated: bool, minimized: bool) -> Toplevel {
        Toplevel { app_id: app_id.into(), fullscreen, activated, minimized, outputs: vec![] }
    }

    fn with(list: Vec<Toplevel>) -> Toplevels {
        Toplevels { list: list.into_iter().enumerate().map(|(i, t)| (i as u32, t)).collect(), ..Default::default() }
    }

    #[test]
    fn fullscreen_windows_cover() {
        assert!(!with(vec![]).covers(None, false, &[]));
        assert!(!with(vec![tl("a", false, true, false)]).covers(None, false, &[]));
        assert!(with(vec![tl("a", true, false, false)]).covers(None, false, &[]));
    }

    #[test]
    fn only_active_minimized_and_ignored_ids() {
        let t = with(vec![tl("org.mpv.mpv", true, false, false)]);
        assert!(!t.covers(None, true, &[]));
        assert!(!t.covers(None, false, &["mpv".into()]));
        assert!(!with(vec![tl("a", true, true, true)]).covers(None, false, &[]));
        assert!(with(vec![tl("a", true, true, false)]).covers(None, true, &["b".into()]));
    }
}
