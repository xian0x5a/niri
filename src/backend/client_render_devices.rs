//! Dmabuf globals that move clients matched by `client-rule`s onto a non-primary render device.
//!
//! A client allocates its buffers on the device that its dmabuf default feedback names as
//! `main_device`. niri therefore gives each assigned device its own dmabuf global, visible only to
//! the clients assigned to that device, and hides the primary global from them. Every client sees
//! exactly one dmabuf global. niri still imports and composites every buffer on the primary
//! device.
//!
//! These globals can only be created before any client connects. While wayland-backend creates a
//! global, its filter does not know the global yet and lets libwayland announce it to every
//! connected client; a client that then binds it is disconnected with a protocol error.

use std::collections::HashMap;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, ensure, Context as _};
use niri_config::Config;
use smithay::backend::allocator::format::FormatSet;
use smithay::backend::allocator::{Format, Modifier};
use smithay::backend::drm::{DrmNode, NodeType};
use smithay::reexports::calloop::timer::{TimeoutAction, Timer};
use smithay::reexports::wayland_server::Client;
use smithay::wayland::dmabuf::{DmabufFeedback, DmabufFeedbackBuilder, DmabufGlobal};

use crate::niri::{ClientState, Niri, State};

/// Dmabuf globals for the render devices that client rules assign instead of the primary one.
#[derive(Debug, Default)]
pub struct ClientDmabufGlobals {
    globals: HashMap<DrmNode, DmabufGlobal>,
}

impl ClientDmabufGlobals {
    /// Creates the dmabuf global for the clients assigned `node`.
    ///
    /// Fails once a client has connected; see the module documentation.
    pub fn create(
        &mut self,
        niri: &mut Niri,
        node: DrmNode,
        primary_formats: &FormatSet,
    ) -> anyhow::Result<()> {
        ensure!(
            !niri.any_client_connected,
            "a client already connected, so the global would disconnect clients that bind it"
        );
        ensure!(
            !self.globals.contains_key(&node),
            "{node} already has a client dmabuf global"
        );

        let feedback = client_device_feedback(node, primary_formats)?;
        let global = niri
            .dmabuf_state
            .create_global_with_filter_and_default_feedback::<State, _>(
                &niri.display_handle,
                &feedback,
                move |client| client_render_device(client) == Some(node),
            );
        debug!("created the dmabuf global for client render device {node}");

        self.globals.insert(node, global);
        Ok(())
    }

    /// Whether clients can be assigned `node`.
    pub fn contains(&self, node: DrmNode) -> bool {
        self.globals.contains_key(&node)
    }

    /// Whether `global` is one of these globals.
    pub fn contains_global(&self, global: &DmabufGlobal) -> bool {
        self.globals.values().any(|own| own == global)
    }

    /// Removes the global of a render device that went away.
    pub fn remove(&mut self, niri: &mut Niri, node: DrmNode) {
        if let Some(global) = self.globals.remove(&node) {
            debug!("removing the dmabuf global for client render device {node}");
            destroy_dmabuf_global_later(niri, global);
        }
    }

    /// Removes every global, for example when the primary renderer that imports their buffers
    /// goes away.
    pub fn clear(&mut self, niri: &mut Niri) {
        for (node, global) in self.globals.drain() {
            debug!("removing the dmabuf global for client render device {node}");
            destroy_dmabuf_global_later(niri, global);
        }
    }
}

/// Default dmabuf feedback for clients assigned `node`.
///
/// `main_device` and the only tranche both name `node`, so clients allocate there. Chromium reads
/// formats only from tranches that target the main device. The tranche lists only LINEAR formats
/// that the primary renderer can import, because niri composites on the primary device and LINEAR
/// is the layout that works across GPUs.
pub fn client_device_feedback(
    node: DrmNode,
    primary_formats: &FormatSet,
) -> anyhow::Result<DmabufFeedback> {
    let formats: Vec<Format> = primary_formats
        .iter()
        .filter(|format| format.modifier == Modifier::Linear)
        .copied()
        .collect();
    ensure!(
        !formats.is_empty(),
        "the primary renderer cannot import any LINEAR formats"
    );

    DmabufFeedbackBuilder::new(node.dev_id(), formats)
        .build()
        .context("error building dmabuf feedback")
}

/// Filter for the primary dmabuf global, which clients assigned another device must not see.
pub fn sees_primary_dmabuf_global(client: &Client) -> bool {
    client_render_device(client).is_none()
}

fn client_render_device(client: &Client) -> Option<DrmNode> {
    client
        .get_data::<ClientState>()
        .and_then(|data| data.render_device)
}

/// Whether niri may expose the legacy wl_drm global.
///
/// libwayland cannot hide a wl_drm global that EGL created from individual clients. Chromium takes
/// the wl_drm device as its render node before it reads the dmabuf main device, so wl_drm must
/// stay hidden while any client rule assigns a render device. Backends refuse assignments while
/// wl_drm is exposed: Chromium would render on the wl_drm device with formats meant for another
/// one.
pub fn wl_drm_allowed(config: &Config) -> bool {
    !config
        .client_rules
        .iter()
        .any(|rule| rule.render_device.is_some())
}

/// Resolves a configured device path to its DRM render node.
pub fn render_node_from_path(path: &Path) -> anyhow::Result<DrmNode> {
    let node = DrmNode::from_path(path).context("error opening the path as a DRM node")?;
    if node.ty() == NodeType::Render {
        return Ok(node);
    }

    match node.node_with_type(NodeType::Render) {
        Some(render_node) => render_node.context("error opening the render node"),
        None => bail!("the DRM device has no render node"),
    }
}

/// Disables a dmabuf global now and destroys it later.
///
/// Clients that saw the global may still bind it in the meantime; destroying it right away would
/// make those binds fail with a protocol error.
pub fn destroy_dmabuf_global_later(niri: &mut Niri, global: DmabufGlobal) {
    niri.dmabuf_state
        .disable_global::<State>(&niri.display_handle, &global);
    niri.event_loop
        .insert_source(
            Timer::from_duration(Duration::from_secs(10)),
            move |_, _, state| {
                state
                    .niri
                    .dmabuf_state
                    .destroy_global::<State>(&state.niri.display_handle, global);
                TimeoutAction::Drop
            },
        )
        .unwrap();
}
