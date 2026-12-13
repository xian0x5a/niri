### Overview

Client rules apply to a Wayland client connection when niri accepts it, before the client creates any window.
They have `match` and `exclude` directives that work like [window rule](./Configuration:-Window-Rules.md) matching: a rule applies when any `match` matches (or there is no `match`) and no `exclude` matches.
When several rules set the same property, the last matching rule wins.

Client rules can only match the process that opened the connection, not app ID or title, because their properties are fixed for the lifetime of the connection.

```kdl
client-rule {
    match exe="^/opt/google/chrome/chrome$"
    exclude exe="chrome_crashpad"

    render-device "/dev/dri/by-path/pci-0000:79:00.0-render"
}
```

### Matchers

#### `exe`

Matches a regular expression against the executable path of the process that opened the Wayland connection, as read from `/proc/<pid>/exe` when niri accepts the connection.

It does not match when niri cannot identify the client process or read its executable path, or when the path is not valid UTF-8.
When a running program's executable is replaced on disk, for example by a package upgrade, Linux appends ` (deleted)` to the path, so a pattern anchored with `$` stops matching new connections from that process.
A process can choose how it is launched, so do not use this matcher as a security check.

The executable belongs to the Wayland connection.
A new window opened by an already-running browser or another single-instance application uses the existing process's connection.
Every X11 application running through Xwayland Satellite shares the `xwayland-satellite` connection.

### Properties

#### `render-device`

Makes matching clients allocate their buffers on this DRM render device instead of niri's render device.
Niri still composites on its own render device, by default the one set with [`render-drm-device`](./Configuration:-Debug-Options.md#render-drm-device).
Use the same path format, for example a stable `/dev/dri/by-path/...-render` link.

```kdl
client-rule {
    match exe="^/opt/google/chrome/chrome$"
    match exe="/electron$"

    render-device "/dev/dri/by-path/pci-0000:79:00.0-render"
}
```

Niri advertises the device as the client's linux-dmabuf main device and offers only formats with the LINEAR modifier, which niri's render device can import.
Clients that pick their GPU from the compositor's main device, such as Chromium and Electron, then render on that device without any command-line flags or environment variables.
Whether other clients follow the main device depends on their graphics stack.
A matching client that renders on another GPU anyway still receives only LINEAR formats, so assign only clients that follow the main device.
Niri does not send these clients direct scanout hints.

The assigned device must be able to render into LINEAR buffers.
Mesa drivers can; the proprietary NVIDIA driver (tested with 620.85.02) cannot allocate the LINEAR buffers Chromium asks for, so Chromium assigned to an NVIDIA device falls back to software rendering.
Assign clients away from an NVIDIA GPU rather than onto one.

Niri can assign only GPUs that it renders on when it starts, because it must set up each GPU's buffer-sharing global before any client connects.
GPUs that appear later, or that niri cannot render on, cannot be assigned.
Niri keeps a client on its own render device and logs a warning when the configured path is not a DRM device or is not one of those GPUs.
Niri logs which device each matching client received.

When niri starts with a `render-device` rule in its configuration, it does not expose the legacy `wl_drm` global.
Chromium takes its GPU from `wl_drm` when it can see it, and niri cannot hide `wl_drm` from individual clients.
If niri started without such a rule and exposed `wl_drm`, it assigns no render devices until it restarts, and a configuration reload that adds the first rule only logs a warning for each matching client.
Likewise, removing the last rule keeps `wl_drm` hidden until niri restarts.

This property currently works only when niri runs on a TTY or nested in a winit window.
