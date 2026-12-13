//! Render devices that client rules assign, as Wayland clients observe them over dmabuf.

use std::collections::BTreeSet;
use std::os::unix::net::UnixStream;
use std::path::PathBuf;

use smithay::backend::allocator::{Format, Fourcc, Modifier};
use smithay::backend::drm::DrmNode;
use smithay::backend::renderer::element::RenderElementStates;
use smithay::reexports::wayland_protocols::wp::linux_dmabuf::zv1::client::zwp_linux_dmabuf_feedback_v1::TrancheFlags;
use smithay::wayland::dmabuf::DmabufFeedbackBuilder;

use super::client::{ClientId, DmabufFeedback, DmabufFeedbackObject, DmabufTranche};
use super::*;
use crate::backend::client_render_devices::{sees_primary_dmabuf_global, ClientDmabufGlobals};
use crate::backend::tty::SurfaceDmabufFeedback;
use crate::niri::State;
use crate::utils::client_rules::{ClientProcess, ResolvedClientRules};
use niri_config::client_rule::Match;
use niri_config::{ClientRule, Config};

/// dev_t that stands in for the primary render device.
///
/// Clients receive dev_t values as opaque numbers, so it need not name a real device; it only must
/// differ from the assigned node.
const PRIMARY_DEVICE: libc::dev_t = 0xdead_0001;

/// dev_t of the per-surface feedback that niri builds for the primary device.
const SURFACE_FEEDBACK_DEVICE: libc::dev_t = 0xdead_0002;

/// Formats the primary renderer can import, mixing LINEAR and non-LINEAR modifiers.
fn primary_formats() -> Vec<Format> {
    [
        (Fourcc::Argb8888, Modifier::Linear),
        (Fourcc::Argb8888, Modifier::I915_x_tiled),
        (Fourcc::Xrgb8888, Modifier::Linear),
        (Fourcc::Xrgb8888, Modifier::Invalid),
        (Fourcc::Abgr8888, Modifier::I915_y_tiled),
    ]
    .into_iter()
    .map(|(code, modifier)| Format { code, modifier })
    .collect()
}

fn format_set(formats: impl IntoIterator<Item = Format>) -> BTreeSet<(u32, u64)> {
    formats
        .into_iter()
        .map(|format| (format.code as u32, u64::from(format.modifier)))
        .collect()
}

/// Escapes `text` to match itself literally; niri does not depend on the regex crate directly.
fn escape_regex(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            // The regex crate rejects escaped `<` and `>`, which are word boundary assertions.
            let escape = c.is_ascii_punctuation() && !matches!(c, '<' | '>');
            escape.then_some('\\').into_iter().chain([c])
        })
        .collect()
}

/// `DrmNode` validates against sysfs, so the assigned device must exist on the host.
fn host_render_node() -> Option<(PathBuf, DrmNode)> {
    let mut paths: Vec<_> = std::fs::read_dir("/dev/dri")
        .ok()?
        .filter_map(|entry| entry.ok())
        .map(|entry| entry.path())
        .filter(|path| {
            path.file_name()
                .is_some_and(|name| name.to_string_lossy().starts_with("renderD"))
        })
        .collect();
    paths.sort();
    paths
        .into_iter()
        .find_map(|path| Some((path.clone(), DrmNode::from_path(path).ok()?)))
}

/// Headless niri with an output, the primary dmabuf global, and the global for `node`, created the
/// way the TTY backend creates them.
struct Setup {
    f: Fixture,
    node: DrmNode,
    _client_globals: ClientDmabufGlobals,
}

impl Setup {
    fn new() -> Option<Self> {
        Self::with_client_rules(|_| Vec::new())
    }

    /// `client_rules` receives the path of the assigned render node.
    fn with_client_rules(client_rules: impl FnOnce(&PathBuf) -> Vec<ClientRule>) -> Option<Self> {
        let Some((node_path, node)) = host_render_node() else {
            eprintln!("skipping: the host has no DRM render node");
            return None;
        };
        assert_ne!(node.dev_id(), PRIMARY_DEVICE);

        let config = Config {
            client_rules: client_rules(&node_path),
            ..Config::default()
        };
        let mut f = Fixture::with_config(config);
        f.add_output(1, (1920, 1080));

        let niri = f.niri();
        let primary_feedback = DmabufFeedbackBuilder::new(PRIMARY_DEVICE, primary_formats())
            .build()
            .unwrap();
        niri.dmabuf_state
            .create_global_with_filter_and_default_feedback::<State, _>(
                &niri.display_handle,
                &primary_feedback,
                sees_primary_dmabuf_global,
            );

        let mut client_globals = ClientDmabufGlobals::default();
        client_globals
            .create(niri, node, &primary_formats().into_iter().collect())
            .unwrap();

        Some(Self {
            f,
            node,
            _client_globals: client_globals,
        })
    }

    fn default_feedback(&mut self, id: ClientId) -> Vec<DmabufFeedback> {
        let feedback = self.f.client(id).default_dmabuf_feedback();
        self.f.roundtrip(id);
        feedback.received()
    }

    /// Maps a window for client `id` and returns its surface feedback object.
    fn map_window_with_feedback(&mut self, id: ClientId) -> DmabufFeedbackObject {
        let window = self.f.client(id).create_window();
        let surface = window.surface.clone();
        window.commit();
        self.f.roundtrip(id);

        let window = self.f.client(id).window(&surface);
        window.attach_new_buffer();
        window.ack_last_and_commit();
        self.f.double_roundtrip(id);

        let feedback = self.f.client(id).surface_dmabuf_feedback(&surface);
        self.f.roundtrip(id);
        feedback
    }
}

#[test]
fn assigned_client_sees_only_its_render_device() {
    let Some(mut s) = Setup::new() else { return };
    let node = s.node.dev_id();

    let id = s.f.add_client_with_render_device(s.node);

    assert_eq!(s.f.client(id).dmabuf_global_count(), 1);
    let linear = primary_formats()
        .into_iter()
        .filter(|format| format.modifier == Modifier::Linear);
    assert_eq!(
        s.default_feedback(id),
        vec![DmabufFeedback {
            main_device: Some(node),
            tranches: vec![DmabufTranche {
                target_device: Some(node),
                // Version 5 has no sampling flag.
                flags: TrancheFlags::empty(),
                formats: format_set(linear),
            }],
        }]
    );
}

#[test]
fn unassigned_client_keeps_primary_render_device() {
    let Some(mut s) = Setup::new() else { return };

    // No client rules are configured, so niri assigns no render device.
    let id = s.f.add_client();

    assert_eq!(s.f.client(id).dmabuf_global_count(), 1);
    assert_eq!(
        s.default_feedback(id),
        vec![DmabufFeedback {
            main_device: Some(PRIMARY_DEVICE),
            tranches: vec![DmabufTranche {
                target_device: Some(PRIMARY_DEVICE),
                flags: TrancheFlags::empty(),
                formats: format_set(primary_formats()),
            }],
        }]
    );
}

#[test]
fn surface_feedback_skips_assigned_clients() {
    let Some(mut s) = Setup::new() else { return };

    let assigned = s.f.add_client_with_render_device(s.node);
    let unassigned = s.f.add_client();
    let assigned_feedback = s.map_window_with_feedback(assigned);
    let unassigned_feedback = s.map_window_with_feedback(unassigned);

    let assigned_before = assigned_feedback.received();
    let unassigned_before = unassigned_feedback.received();
    assert_eq!(assigned_before.len(), 1);
    assert_eq!(assigned_before[0].main_device, Some(s.node.dev_id()));
    assert_eq!(unassigned_before.len(), 1);
    assert_eq!(unassigned_before[0].main_device, Some(PRIMARY_DEVICE));

    let render = DmabufFeedbackBuilder::new(SURFACE_FEEDBACK_DEVICE, primary_formats())
        .build()
        .unwrap();
    let feedback = SurfaceDmabufFeedback {
        render: render.clone(),
        scanout: render,
    };
    let output = s.f.niri_output(1);
    s.f.niri()
        .send_dmabuf_feedbacks(&output, &feedback, &RenderElementStates::default());
    s.f.roundtrip(assigned);
    s.f.roundtrip(unassigned);

    let unassigned_after = unassigned_feedback.received();
    assert_eq!(unassigned_after.len(), 2);
    assert_eq!(
        unassigned_after[1].main_device,
        Some(SURFACE_FEEDBACK_DEVICE)
    );
    assert_eq!(assigned_feedback.received(), assigned_before);
}

#[test]
fn assigned_client_on_dmabuf_v6_finds_its_device_in_the_sampling_tranche() {
    let Some(mut s) = Setup::new() else { return };
    let node = s.node.dev_id();

    let id = s.f.add_client_with_render_device(s.node);
    s.f.client(id).bind_dmabuf(6);

    let linear = primary_formats()
        .into_iter()
        .filter(|format| format.modifier == Modifier::Linear);
    assert_eq!(
        s.default_feedback(id),
        vec![DmabufFeedback {
            // Version 6 has no main_device event; the sampling tranche names the device instead.
            main_device: None,
            tranches: vec![DmabufTranche {
                target_device: Some(node),
                flags: TrancheFlags::Sampling,
                formats: format_set(linear),
            }],
        }]
    );
}

#[test]
fn client_falls_back_to_primary_when_backend_refuses_its_render_device() {
    // The in-process test client presents this test binary as its executable.
    let exe = std::env::current_exe().unwrap();
    let exe = format!("^{}$", escape_regex(exe.to_str().unwrap()));
    let rules = |node_path: &PathBuf| {
        vec![ClientRule {
            matches: vec![Match {
                exe: Some(exe.parse().unwrap()),
            }],
            excludes: Vec::new(),
            render_device: Some(node_path.clone()),
        }]
    };
    // The rule names the render node that has a client dmabuf global, so a client wrongly assigned
    // it would see that global's feedback instead of the primary one.
    let Some(mut s) = Setup::with_client_rules(rules) else {
        return;
    };

    // Positive control: the rule matches the connecting client, so the fallback below comes from
    // the backend's refusal and not from an unmatched rule. Test clients live in this process, so
    // any socket peer in this process presents the same facts as theirs.
    let rules = s.f.niri().config.borrow().client_rules.clone();
    let (_client_end, server_end) = UnixStream::pair().unwrap();
    let process = ClientProcess::capture(&server_end).unwrap();
    let resolved = ResolvedClientRules::compute(&rules, Some(&process));
    assert!(rules[0].render_device.is_some());
    assert_eq!(resolved.render_device, rules[0].render_device);

    // The headless backend refuses every render device; State::insert_client asks it.
    let id = s.f.add_client();

    assert_eq!(s.f.client(id).dmabuf_global_count(), 1);
    let feedback = s.default_feedback(id);
    assert_eq!(feedback.len(), 1);
    assert_eq!(feedback[0].main_device, Some(PRIMARY_DEVICE));
}

#[test]
fn client_dmabuf_global_cannot_be_created_after_a_client_connected() {
    let Some(mut s) = Setup::new() else { return };
    let id = s.f.add_client();

    let mut late_globals = ClientDmabufGlobals::default();
    let result = late_globals.create(s.f.niri(), s.node, &primary_formats().into_iter().collect());
    assert!(result.is_err());
    assert!(!late_globals.contains(s.node));

    // The client panics on a protocol error, so this roundtrip also checks that it stays connected.
    s.f.double_roundtrip(id);
    assert_eq!(s.f.client(id).dmabuf_global_count(), 1);
}
