---
status: open
---

# Client render device rules (N1)

## Goal

Let a `client-rule` assign a Wayland client a render GPU other than niri's primary one. The client then allocates its buffers on that GPU, and niri still composites on the primary GPU. N1 is the smallest end-to-end version: an `exe` matcher, a `render-device` action, and the TTY backend.

## Intention

The host renders niri on an NVIDIA dGPU (`0000:01:00.0`, `renderD128`) because Sunshine screencopy needs it, while heavy desktop apps should run on the AMD iGPU (`0000:79:00.0`, `renderD129`). Today, per-app launcher wrappers in the dotfiles repo add `--render-node-override` and similar flags. Those wrappers break easily. For example, T3 Code's AppImage self-update relaunched without its argv and fell back to CPU rendering. One allocator in the compositor replaces every wrapper. Clients choose their GPU from what niri advertises, so they need no flags or environment.

## Background facts

- Chromium/Electron (`ui/ozone/platform/wayland/host`, main as of 2026-12):
  - It binds `zwp_linux_dmabuf_v1` at version 4 at most, so the v6 sampling-device request never reaches niri from Chromium.
  - `OnMainDevice` → `WaylandConnection::SetRenderNodePath` appends `--render-node-override=<render node of main_device>` if the switch is not already set. The first caller wins.
  - `WaylandDrm::Authenticate` (the `wl_drm.device` event) also calls `SetRenderNodePath`, and both binders round-trip in their constructors. niri creates the wl_drm global before the dmabuf global, so Chromium receives wl_drm's device first. **If a routed client can see wl_drm, Chromium stays on the primary GPU.**
  - `OnTrancheDone` keeps formats only from tranches whose target device equals `main_device`. The tranche that carries the formats must therefore target the assigned device.
  - When the override differs from `main_device`, Chromium restricts itself to LINEAR. When they are equal, it uses whatever modifiers the tranche advertises. niri must therefore advertise only LINEAR modifiers.
- With default glvnd vendor order, EGL on AMD's gbm device resolves to Mesa and EGL on NVIDIA's resolves to NVIDIA, so clients need no env vars. The user confirmed that Chrome rendering on AMD with LINEAR buffers, imported by niri on NVIDIA, works smoothly today.
- wayland-backend's global filter (`sys/server_impl`) returns `true` for globals it did not create. libwayland therefore cannot hide the EGL-created `wl_drm` global from individual clients.
- smithay seeds a surface's `SurfaceDmabufFeedbackState` from the default feedback of the global the client bound (`DmabufHandler::new_surface_feedback` defaults to `None`). niri replaces it only from `Niri::send_dmabuf_feedbacks`.
- The TTY backend imports every client dmabuf on the primary renderer (`Tty::import_dmabuf`) and pins `Dmabuf::node` to the primary node when the client left it unset (v4/v5 clients). Buffers from routed clients take that same direct-import path.
- The live niri logs `got render node: renderD129`, so niri already runs a working renderer on the AMD iGPU.

## Scope and constraints

- Rules match process fields captured when niri accepts the connection, because the GPU is fixed per connection before any toplevel exists. N1 matches `exe`, a regex on the target of `/proc/<pid>/exe`. It does not match `cmdline`, systemd scopes, app-id, or title.
- Syntax follows window rules: repeated `match` (OR), `exclude`, and regex values. When several rules match, the last one that sets `render-device` wins. The action is `render-device "<path>"`, in the same path format as `debug { render-drm-device }`.
- An unmatched client keeps the primary device, exactly as today. An unknown process (no credentials, or an unreadable exe) does not match `exe`.
- If the rule's device does not resolve to a DRM render node, has no working niri renderer, or yields no LINEAR formats, niri warns and falls back to the primary device. A client must never end up without a usable GPU.
- A routed client sees exactly one dmabuf global. Its feedback has `main_device` set to the assigned device, plus one tranche that targets that device and lists the primary renderer's importable formats with the LINEAR modifier only.
- Per-surface feedback never contradicts a routed client's default feedback. niri skips routed clients when it re-sends surface feedback, so their direct scanout is off in N1.
- Backends: TTY. The winit backend gets the same glue because a nested niri can then exercise Chrome routing end to end without touching the live session. Headless does not support routing and falls back.
- Logs show each assignment and fallback with the pid, exe, and device.
- Do not restart, replace, or reinstall the live niri, and do not kill user apps. The live test is the user's call.

## Work plan

1. Config: add `niri-config/src/client_rule.rs` (`ClientRule { matches, excludes, render_device }` and `Match { exe }`), register `client-rule` as a multipart top-level node, and update the full-config parse snapshot mechanically.
2. Capture and resolution: add `src/utils/client_rules.rs`, which holds `ClientProcess::capture(&UnixStream)` (peer pid and exe) and `ResolvedClientRules::compute(rules, process)`.
3. Shared backend helper: add `src/backend/client_render_devices.rs`. It holds:
   - render-node resolution for a configured path;
   - the LINEAR-only feedback for an assigned device;
   - `ClientDmabufGlobals`, one lazily created, filtered dmabuf global per assigned device;
   - the primary-global filter;
   - the wl_drm policy;
   - a shared "disable now, destroy later" helper.
4. Client insertion: add `State::insert_client`, which captures the process, resolves rules, asks the backend for the device, logs, and passes the node to `Niri::insert_client`. The node is stored in `ClientState::render_device`. Move all callers to `State::insert_client`.
5. TTY: filter the primary global, implement `client_render_device`, tear down client globals when their device or the primary renderer goes away, and skip wl_drm when any rule sets `render-device`.
6. Winit: filter the primary global, implement `client_render_device` with an open check (winit has no view of other GPUs), and apply the same wl_drm policy.
7. Per-surface feedback: in `Niri::send_dmabuf_feedbacks`, skip windows, layer surfaces, lock surfaces, the DnD icon, and cursor surfaces that belong to routed clients.
8. Config reload: warn when render-device rules first appear while wl_drm may still be bound. wl_drm cannot be removed safely at runtime.
9. Docs: add a wiki page `Configuration:-Client-Rules.md` and link it from the sidebar and the configuration introduction.

## Validation

- Static checks: `cargo fmt --check`, `cargo clippy --all-targets`, and the CI feature `cargo check` variants that touch backend code.
- Existing tests: niri-config (including wiki parsing) and the niri test suite.
- New tests, written by one independent test agent after the production commit:
  - parsing `client-rule`;
  - rule resolution (exe match, exclude, last wins, unknown process fails closed);
  - peer exe capture through a helper process;
  - fixture integration over real Wayland connections:
    - a routed client sees exactly one dmabuf global, whose default feedback's main device is the assigned node and whose formats are LINEAR only;
    - an unrouted client sees the primary global;
    - `send_dmabuf_feedbacks` leaves a routed client's surface feedback untouched.
- Nested end-to-end check, run by the agent: a nested winit niri with an `exe` rule for `/opt/google/chrome/chrome` → AMD. A fresh, unwrapped Chrome (its own `--user-data-dir`, with no GPU flags or env) should get a GPU process with `--render-node-override=/dev/dri/renderD129` and Mesa/radeonsi mapped, with no `--use-gl=disabled`. Its window should display. An unmatched client should stay on NVIDIA.
- Live TTY check, run by the user: exact steps are in the handoff, and the user decides when to run them.
- An independent reviewer audits the production change and the tests before shipping.

## Progress

- [x] Investigated the smithay dmabuf API, the niri TTY/winit dmabuf paths, the Chromium source, and the live device layout.
- [ ] Production implementation committed.
- [ ] Tests added by the test agent.
- [ ] Nested end-to-end Chrome check.
- [ ] Independent review and fixes.
- [ ] Live TTY check, awaiting the user's decision.

## Decisions

- **Per-device filtered dmabuf globals, created lazily.** Each assigned device gets one `zwp_linux_dmabuf_v1` global. Its filter admits only clients whose `ClientState::render_device` equals that node. The primary global admits only clients without an assignment. The assignment is immutable per connection, so filters stay pure. A global appears on first use, so config reloads that introduce new devices need no extra plumbing.
- **Usability check on TTY: niri must already run a renderer on the device.** This reuses niri's own hardware and non-software EGL validation and respects `ignore-drm-device`. Rejected: only opening the render node, because a node that opens can still lack a working userspace driver, and the client would then fall back to software rendering, the failure this feature exists to remove.
- **Hide wl_drm when any rule sets `render-device`; keep it otherwise.** Weighted matrix, with criteria routing works 35, unmatched behavior unchanged 25, simplicity 25, reload robustness 15:

  | ID | Option | Routing | Unchanged | Simple | Reload | Total |
  | --- | --- | --- | --- | --- | --- | --- |
  | W1 | Skip wl_drm only when render-device rules exist | 4.5 | 4 | 3 | 3 | 3.78 |
  | W2 | Never bind wl_drm | 5 | 3 | 5 | 5 | 4.50 |
  | W3 | Create client globals before wl_drm so they come first in the registry | 3 | 5 | 2 | 1 | 2.95 |

  W2 scores highest, but it removes wl_drm for configs that never use this feature, which contradicts "unmatched clients exactly as today". For a config with render-device rules, W1 behaves exactly like W2. W1 is chosen because the feature stays strictly opt-in. W3 was rejected because it depends on Chromium's internal ordering and breaks after any reload that adds a device. Every unmatched client still renders on the primary GPU, through dmabuf feedback instead of wl_drm.
- **LINEAR-only tranche that targets the assigned device.** This mirrors the path that works today. Chromium needs the tranche target to equal `main_device`.
- **No direct scanout for routed clients in N1.** niri skips their per-surface feedback, so the surfaces keep the client's own default feedback.
- **Winit glue ships with N1.** It is about 20 lines over the shared helper, and it lets a nested niri verify Chrome routing on real hardware without touching the live session.

## Surprises and discoveries

- Chromium sets its render node from whichever of `wl_drm.device` and dmabuf `main_device` arrives first. On this host, wl_drm comes first, so dmabuf feedback alone cannot route Chromium.

## Known limits

- A v6 client that calls `set_sampling_device(<assigned device>)` makes smithay's multi-GPU renderer import on that device and copy. This works but is slower. No known client binds v6 today: Chromium binds v4.
- If an assigned device or the primary renderer disappears at runtime, connected routed clients lose dmabuf until they reconnect. New clients fall back to the primary device.
- Every X11 client shares the xwayland-satellite connection, so they cannot be routed individually.
- When the first render-device rule appears through a config reload, wl_drm stays visible until niri restarts, so Chromium-based clients may keep using the primary GPU until then. niri logs a warning.

## Outcomes and retrospective

Pending.
