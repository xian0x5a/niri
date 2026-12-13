# Route clients to a render GPU through per-GPU dmabuf globals created at startup

A Wayland client allocates its buffers on the device that its linux-dmabuf default feedback names, so `client-rule` assigns a GPU by giving each non-primary GPU its own `zwp_linux_dmabuf_v1` global. That global is visible only to the clients assigned that GPU, which in turn do not see the primary global. It offers only LINEAR formats that the primary renderer can import, because niri still composites every buffer on the primary GPU. These globals are created during backend init, before any client connects: while wayland-backend creates a global, its filter does not know that global yet and lets libwayland announce it to every connected client, and a client that binds a global its filter hides is disconnected with a protocol error. niri also stops binding EGL's wl_drm global whenever the startup config contains a `render-device` rule. libwayland cannot hide wl_drm from individual clients, and Chromium takes its render node from wl_drm before it reads the dmabuf main device.

## Considered Options

- **Create a GPU's global when the first matching client connects.** Rejected: the new global was announced to every connected client, and unrelated clients that bound it were disconnected.
- **Patch wayland-backend so its filter knows a global while creating it.** This would allow assigning hot-plugged GPUs, but niri would have to carry a patched dependency until upstream releases the fix. Worth revisiting if hot-plugged GPUs matter.
- **One dmabuf global with per-client default feedback.** Rejected: it needs a hook that smithay does not provide.
- **Never bind wl_drm.** Simplest, but it changes behavior for configs that do not use the feature.
- **Create the client globals before wl_drm, so they come first in the registry.** Rejected: it depends on Chromium's internal ordering and breaks after any reload that adds a GPU.

## Consequences

- Only GPUs that niri renders on at startup can be assigned.
- If the config had no `render-device` rule at startup, adding one takes effect only after a restart.
- Assigned clients get no per-surface dmabuf feedback, so they get no direct-scanout hints.
