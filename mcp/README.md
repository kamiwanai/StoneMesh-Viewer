# StoneMesh Viewer MCP server and local HTTP API

StoneMesh Viewer can act as an inspection tool for coding agents: open a model or folder, read geometry statistics, orbit/zoom the camera, toggle textures and polygon edges, and capture clean PNG screenshots from any angle.

The integration has two layers:

1. **Local HTTP API inside `StoneMeshViewer.exe`** — enabled with `--api` (or `--headless`). Bound to `127.0.0.1` only.
2. **MCP server in `StoneMeshMcp.exe`** — a small native Rust stdio Model Context Protocol server with no third-party or Python runtime dependencies. It starts the viewer automatically in hidden headless mode, or attaches to an already running API, and wraps it in agent-friendly tools. The MCP process itself uses about 0.5–0.7 MB of private working set while idle; the viewer process is started only on demand and stopped after 60 seconds without tool calls by default.

Screenshots default to **low resolution (512×512)** on both layers to keep agent context small. The agent chooses a preset (`thumb`, `low`, `medium`, `high`) or custom dimensions when it needs more or less detail.

For ready-to-paste instructions for an agent, see [AGENT_INSTRUCTIONS.md](AGENT_INSTRUCTIONS.md).

## Requirements

- Windows 11 x64.
- `StoneMeshViewer.exe` and `StoneMeshMcp.exe` version 0.5.0 or newer in `dist\` (or anywhere; point the configs to the two EXEs). No Python, Node, or pip packages are required.
- Rust is needed only to build the binaries from source.

Build both binaries and place them in `dist\`:

```powershell
cargo +stable-x86_64-pc-windows-gnu build --release --locked
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item .\target\release\StoneMeshViewer.exe .\dist\StoneMeshViewer.exe
Copy-Item .\target\release\StoneMeshMcp.exe .\dist\StoneMeshMcp.exe
```

The MCP server looks for `StoneMeshViewer.exe` next to `StoneMeshMcp.exe`, then `dist\StoneMeshViewer.exe`, `target\release\StoneMeshViewer.exe`, and `PATH` relative to the working directory. If none is found, set `STONEMESH_EXE`.

The native server uses about 0.6 MB of private working set and about 1 MB of private bytes while idle (Task Manager “Memory” column). Build size is about 1.05 MB. It does not run a browser, Python interpreter, or HTTP server of its own; by default it talks to the viewer over the loopback API only while handling a tool call, and an explicit opt-in direct stdio transport is also available (see below). It exits when its stdio pipe closes.

## Quick start without an MCP client

Start the viewer with the API enabled. Add a model or folder path if you want it open immediately:

```powershell
.\dist\StoneMeshViewer.exe --api                         # visible window, API on 127.0.0.1:17865
.\dist\StoneMeshViewer.exe --api --headless              # hidden background viewer, no window
.\dist\StoneMeshViewer.exe --api --api-port 18000        # custom port
.\dist\StoneMeshViewer.exe --api .\fixtures\Gallery      # open a folder
```

Check it:

```powershell
curl.exe http://127.0.0.1:17865/v1/health
curl.exe http://127.0.0.1:17865/v1/info
```

| Flag | Meaning |
|---|---|
| `--api` | Start the local HTTP API on `127.0.0.1` (default port `17865`, or `STONEMESH_API_PORT`). |
| `--api-port <port>` | Use a specific port. Implies `--api`. Also accepts `--api-port=<port>`. |
| `--stdio` | Use the internal framed stdio API instead of HTTP. Opens no listener; cannot be combined with `--api`/`--api-port`. Intended for a parent MCP process that owns stdin/stdout pipes. |
| `--headless` | Do not create/show a window or take focus. Implies `--api` unless a port is given or `--stdio` is used. API errors exit with code 1 instead of showing a message box. |

Without `--api`/`--headless`/`--stdio` the viewer works exactly as before and opens no port. `--stdio` alone is not an HTTP switch: it reads bounded newline-delimited JSON frames from stdin and writes only framed responses to stdout; diagnostics go to stderr.

## MCP installation

The same MCP entry works everywhere. Replace `C:\Tools\StoneMesh Viewer` with the absolute path to this repository or installation folder. The entry is just `StoneMeshMcp.exe`; no interpreter arguments are needed. In JSON configs double every backslash in Windows paths.

Environment variables understood by `StoneMeshMcp.exe`:

| Variable | Default | Purpose |
|---|---|---|
| `STONEMESH_EXE` | sibling / auto-detect | Full path to `StoneMeshViewer.exe`. Recommended in client configs. |
| `STONEMESH_TRANSPORT` | `http` | `http` (default loopback API) or `stdio` (direct child stdin/stdout transport, opt-in). |
| `STONEMESH_API_PORT` | `17865` | Port for the HTTP viewer API. If explicitly set and busy, the tool returns an error. Ignored with no effect in stdio mode (stale or invalid values do not fail stdio startup). |
| `STONEMESH_API_URL` | — | Attach to an existing local API URL (`http://127.0.0.1:PORT`). |
| `STONEMESH_VISIBLE` | `0` | Set to `1` to show the viewer window when the MCP server auto-launches it. Headless by default. |
| `STONEMESH_IDLE_TIMEOUT` | `60` | Seconds without tool calls before the MCP server stops a viewer it launched. `0` disables idle shutdown. |
| `STONEMESH_MCP_MAX_SIDE` | `2048` | Maximum width/height in pixels for MCP screenshots (16–4096). |
| `STONEMESH_STARTUP_TIMEOUT` | `20` | Seconds to wait for the viewer API to start. |
| `STONEMESH_MCP_DEBUG` | `0` | Set to `1` to write diagnostics to stderr (never stdout). |

MCP server CLI options (usually not needed in client configs): `--exe PATH`, `--transport http|stdio`, `--port PORT`, `--api-url URL`, `--no-launch`, `--show`, `--startup-timeout SEC`, `--max-side PX`, `--idle-seconds SEC`, `--version`, `--help`. `--port`, `--api-url` and `--no-launch` are HTTP-only and rejected with `--transport stdio`.

### OpenCode

Add it once with the OpenCode CLI (v2.x writes the global config and reloads live):

```powershell
opencode mcp add stonemesh-viewer --global `
  --env 'STONEMESH_EXE=C:\Tools\StoneMesh Viewer\dist\StoneMeshViewer.exe' `
  -- 'C:\Tools\StoneMesh Viewer\dist\StoneMeshMcp.exe'
opencode mcp list
```

Drop `--global` to write the project config instead. OpenCode starts configured local MCP servers with the CLI/server, so the server loads automatically every time OpenCode starts — no separate launcher, service, or Windows startup task is required. `opencode mcp list` should show `✓ stonemesh-viewer connected`.

In OpenCode 2.x the generated section in `~/.config/opencode/opencode.json` looks like this:

```json
{
  "mcp": {
    "servers": {
      "stonemesh-viewer": {
        "type": "local",
        "command": [
          "C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshMcp.exe"
        ],
        "environment": {
          "STONEMESH_EXE": "C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshViewer.exe"
        }
      }
    }
  }
}
```

Older OpenCode versions accept the entry directly under `"mcp"` instead of inside `"mcp.servers"`:

```json
{
  "mcp": {
    "stonemesh-viewer": {
      "type": "local",
      "command": ["C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshMcp.exe"],
      "enabled": true,
      "environment": {
        "STONEMESH_EXE": "C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshViewer.exe"
      }
    }
  }
}
```

If you want the viewer window to appear while the agent works, add `"STONEMESH_VISIBLE": "1"` to `environment`.

### Codex CLI

`~/.codex/config.toml` (usually `C:\Users\<you>\.codex\config.toml`). Single-quoted TOML literal strings avoid backslash escaping on Windows:

```toml
[mcp_servers.stonemesh-viewer]
command = 'C:\Tools\StoneMesh Viewer\dist\StoneMeshMcp.exe'
env = { STONEMESH_EXE = 'C:\Tools\StoneMesh Viewer\dist\StoneMeshViewer.exe' }
startup_timeout_sec = 30
tool_timeout_sec = 120
```

Restart Codex and check the MCP server in its status UI, or ask it to inspect a model using `open_model` and `take_screenshot`.

### Claude Code

```powershell
claude mcp add stonemesh-viewer `
  -e STONEMESH_EXE="C:\Tools\StoneMesh Viewer\dist\StoneMeshViewer.exe" `
  -- "C:\Tools\StoneMesh Viewer\dist\StoneMeshMcp.exe"
```

Add `--scope user` or `--scope project` if you want it outside the current project.

### Claude Desktop, Cursor, and other JSON `mcpServers` clients

Use the same entry in `claude_desktop_config.json` (`%APPDATA%\Claude\claude_desktop_config.json`) or Cursor's `.cursor/mcp.json`:

```json
{
  "mcpServers": {
    "stonemesh-viewer": {
      "command": "C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshMcp.exe",
      "env": {
        "STONEMESH_EXE": "C:\\Tools\\StoneMesh Viewer\\dist\\StoneMeshViewer.exe"
      }
    }
  }
}
```

### How the MCP server starts and stops the viewer

- The MCP process is started by the MCP client (for example OpenCode) when the client starts; it is not a Windows service and needs no PC-startup entry. It sits idle using roughly 0.5–0.7 MB of private working set.
- On the first tool call it checks the API. If nothing is listening on the port, it launches `StoneMeshViewer.exe --api --api-port <port> --headless` and waits for `/v1/health`. The viewer is hidden and does not take focus unless `--show`/`STONEMESH_VISIBLE=1` is used.
- The viewer itself uses much more memory (Direct3D device, loaded geometry and textures), so it only runs while needed: after `STONEMESH_IDLE_TIMEOUT` seconds (default 60) without tool calls, the MCP server stops a viewer it launched. The next tool call starts it again in a fraction of a second. An externally started viewer is never stopped automatically.
- If the default port `17865` is occupied by an unrelated service and the port was not explicitly configured, the MCP server picks a free local port automatically. If you explicitly set `STONEMESH_API_PORT`/`--port`, a conflict is reported as an error instead.
- If a viewer is already running with `--api` on the configured port, the MCP server attaches to it and does not own the process.
- `POST /v1/compare` (used by `compare_models`) requires `--headless`. An attached visible `--api` viewer advertises `compare_available=false`, is left unchanged (read-only capabilities check only), and `compare_models` returns an explicit headless-required error. Use a headless viewer or a separate port; the MCP server's default auto-launch is hidden/headless.
- When the MCP server exits (stdin closes), it stops only a viewer process it started itself. An externally started visible viewer is left running.
- Use `close_viewer` to stop a viewer launched by this MCP server. The next tool call that needs it starts a fresh one.
- For isolated concurrent agent sessions, give each one its own `STONEMESH_API_PORT`; otherwise second sessions attach to the same viewer state.

### Optional direct stdio transport (opt-in)

HTTP remains the default. To make `StoneMeshMcp.exe` launch and talk to its own hidden `StoneMeshViewer.exe` child over direct stdin/stdout pipes without opening a localhost listener, opt in explicitly with `--transport stdio` or `STONEMESH_TRANSPORT=stdio` in that client's environment/arguments. The child is started as `StoneMeshViewer.exe --stdio --headless` (or `--stdio` with `--show`). Multiple MCP sessions using stdio each own an isolated viewer process and do not share or collide on a port.

- Transport frames are newline-delimited bounded JSON objects with positive integer request ids; response ids must match (id `0` is reserved for malformed-frame errors), stale responses from timed-out requests are discarded, and bodies (including PNG screenshots) are base64 in `body_b64` with canonical padding. Request bodies are limited to 1 MiB; responses are limited to 72 MiB (covering the API's 4096x4096 RGBA screenshot worst case with headroom). Malformed or oversized frames return a correlated protocol error; malformed response framing closes the transport. Methods are uppercased like the HTTP parser.
- The viewer serves the same API paths and `View::api_handle` dispatch/status/content-type/body as HTTP, so all MCP tools, binary headless screenshots and headless `compare_models` keep their contracts. Request timeouts send a cancel frame for the same id; the viewer cancels the in-flight compare token. Stderr is drained separately and never mixed into protocol stdout.
- EOF on the viewer's stdin (for example when the MCP pipe closes) stops the viewer loop. MCP idle shutdown and `close_viewer` close the owned child's pipes first, wait briefly for EOF, and kill only the process this MCP instance started. An externally attached HTTP viewer is never affected.
- `--api-url`, `--port`, `--no-launch` and `STONEMESH_API_URL` belong to HTTP mode and are rejected with stdio; `STONEMESH_API_PORT` has no effect in stdio mode. The viewer admits at most two in-flight stdio requests and keeps a request id pending until its response is queued or the transport stops; one response is encoded at a time into a rendezvous output handoff, with a correlated 500 fallback if encoding fails. This transport is opt-in and not yet the default; startup/latency/RAM/CPU comparison with HTTP still requires product-level measurement on the built EXEs.

## Low-resolution screenshot modes

Image payloads are the fastest way to bloat an agent's context window (and sometimes break a session with providers that cap images or request size). Both the API and MCP therefore default to small screenshots and let the agent choose the detail level explicitly.

| `resolution` | Size | Use for |
|---|---|---|
| `thumb` | 256×256 | Quick silhouette, orientation, and “is this the right model?” checks. |
| `low` (default) | 512×512 | Normal shape, material, and moderate detail inspection. 3.5× fewer pixels than 1280×720. |
| `medium` | 768×768 | Finer geometry or texture details after the low-res view shows you where to look. |
| `high` | 1024×1024 | Rare close inspection or small features that are unreadable at 768. Still far smaller than 2K. |
| custom `width`/`height` | 16–4096 (API), capped at 2048 per side in MCP by default | Explicit aspect ratios or larger detail shots. In MCP, `width`/`height` override `resolution`; if only one is given, the other matches it. |

Extra context-saving controls in MCP:

- `take_screenshot(..., output_path="...png", return_image=false)` saves the PNG and returns only metadata, so the image never enters the conversation context.
- `render_views(..., output_dir="...", return_images=false)` renders a batch of angles to disk without inlining any of them. Use it for turntables, then inline only the selected views with `take_screenshot`.
- `contact_sheet(folder, output_path="...png", return_image=false)` renders one labeled thumbnail PNG grid for a whole folder (default 256×256 thumb tiles, 4 columns, up to 64 models) and returns JSON metadata, per-model failures, and `failed_count`. Failed models become labeled error tiles instead of aborting the sheet.
- `scan_folder(folder, recursive?, timeout_ms?)` walks every model sequentially and returns full metadata per file, per-model `failures`, and `duplicate_groups` by content hash — useful for indexing or sorting a library.
- Use `textures=false` (grey clay) to see shape without texture noise; add `edges=true` to inspect wireframe/polygon edges. Both work per shot without changing the live view.
- Avoid Full HD/2K unless the user explicitly needs such an image. The HTTP API still allows up to 4096 px per side for direct callers; MCP's default 2048 px guard exists to prevent accidental context blow-ups.

## MCP tools

All tools start the viewer on demand. Errors are returned as normal MCP tool results with `isError: true` and a readable message.

| Tool | Main arguments | Result |
|---|---|---|
| `viewer_status` | — | Full viewer state: `state` (`empty`/`loading`/`ready`/`error`), current file/folder, model stats, camera, view flags. |
| `get_model_info` | — | Alias of `viewer_status` for agents looking for model information. |
| `list_models` | `folder?` | Supported models and subfolders in a folder (or the folder currently open). Paths, sizes, which model is current. |
| `open_model` | `path`, `timeout_ms?` | Opens a model file or folder, waits for loading, returns info. Opening resets the camera. |
| `step_model` | `delta?` (default `1`), `timeout_ms?` | Opens the next (`1`) or previous (`-1`) model in the current folder, waits for loading, returns info. |
| `set_camera` | `preset?`, `yaw_deg?`, `pitch_deg?`, `zoom?`, `pan_x?`, `pan_y?`, `reset_camera?` | Orbits/pans/zooms and returns updated info. |
| `set_view` | `textures?`, `edges?` | Changes live render flags and returns updated info. |
| `take_screenshot` | `resolution?`, `width?`, `height?`, camera fields, `textures?`, `edges?`, `output_path?`, `return_image?`, `timeout_ms?` | Clean PNG from the current model. Returns metadata and, unless `return_image=false`, MCP image content (`image/png`). |
| `render_views` | `views?`, `resolution?`, `width?`, `height?`, `textures?`, `edges?`, `output_dir?`, `prefix?`, `return_images?`, `timeout_ms?` | Batch-renders 1–12 angles. Each view is a preset string or an object (`name`, camera fields, `resolution`/`width`/`height`, `textures`, `edges`). Default views: `default`, `front`, `right`, `back`, `left`, `top`. |
| `scan_folder` | `folder`, `recursive?`, `timeout_ms?` | Scans every model in a folder sequentially (optionally recursive); returns per-model metadata (`file` info, `content_hash`, full `model` info), `failures` with per-model errors, and `duplicate_groups` by content hash. Leaves the viewer on the last opened model. |
| `contact_sheet` | `folder`, `recursive?`, `columns?`, `resolution?`, `width?`, `height?`, `preset?`, `textures?`, `edges?`, `max_models?`, `output_path?`, `return_image?`, `timeout_ms?` | Renders one thumbnail per model into a single labeled PNG grid (default `thumb` 256×256 tiles, 4 columns, 64 models max). Failed models become labeled error tiles and are listed in `failures`. Returns metadata + optional MCP image content; save with `output_path` + `return_image=false`. |
| `check_references` | `path` | Checks external sidecar references without modifying files: OBJ `mtllib`/MTL `map_Kd` textures, glTF/GLB external buffers/images (and short buffers), FBX external textures. Returns per-reference `status` (`ok`/`missing`/`invalid`) plus summary counts and `ok`. |
| `compare_models` | `reference`, `candidate`, `framing?`, `views?`, `passes?`, `size?`, `tile_size?`, `depth_tolerance?`, `color_tolerance?`, `timeout_ms?`, `return_images?` | Thin headless wrapper over `GET /v1/capabilities` + `POST /v1/compare`. Metrics only: no PNG/images (`return_images` must be false) and no file writes. Passes, views, size, tile size, tolerances, and timeout are bounded against viewer capabilities. Returns structured `status` (`complete`/`incomplete`/`cancelled`/`error`), `qa_status`, input identities, frame, per-view metrics, worst tiles, and errors; non-complete results have `isError: true` and are never success. A visible attached viewer is left unchanged and rejected with the headless requirement; only a viewer launched by this MCP server follows the existing idle/close lifecycle. |
| `close_viewer` | — | Stops a viewer launched by this MCP server; reports when an external viewer was left running. |

### Camera model

The camera is an orbit camera around the normalized model:

- `preset=default` (alias `iso`/`three_quarter`): three-quarter view. `front` (yaw 0°, pitch 0°), `back` (180°), `right` (90°, looks at +X), `left` (-90°), `top` (pitch 89.9°), `bottom` (-89.9°).
- `yaw_deg`: horizontal orbit, normalized to `(-180, 180]`. At 0° you see the model's +Z side; 90° looks from +X, 180° from -Z, -90° from -X.
- `pitch_deg`: tilt from `-89.9` to `89.9`; positive looks from above.
- `zoom`: `1` frames the model to fit; larger values magnify (`0.03`–`80`).
- `pan_x`, `pan_y`: shift in screen half-extents (`±10` clamp), `0` is centered.
- `reset_camera=true` resets to the default framing first, then applies any explicit fields. A preset replaces yaw/pitch; explicit `yaw_deg`/`pitch_deg` override the preset angle. Omitted fields keep their current values.

`open_model` and `step_model` reset the camera. `set_camera` and camera fields passed to `take_screenshot`/`render_views` persist in the live viewer; `textures`/`edges` passed to a shot apply only to that shot.

### Model info fields

`info` returned by the tools and `GET /v1/info`:

```json
{
  "app": "StoneMesh Viewer",
  "version": "0.5.0",
  "state": "ready",
  "error": null,
  "file": {
    "name": "Amphora.obj",
    "path": "D:\\Models\\Amphora.obj",
    "index": 0,
    "count": 11,
    "format": "obj",
    "size_bytes": 169453
  },
  "directory": "D:\\Models",
  "file_count": 11,
  "model": {
    "format": "obj",
    "file_size_bytes": 169453,
    "vertices": 10752,
    "parts": 1,
    "textured_parts": 1,
    "faces": 1792,
    "quads": 1792,
    "triangles": 0,
    "gpu_bytes": 1306624,
    "bounds": {
      "min": [-0.75966, -0.95, -0.75966],
      "max": [0.75966, 0.95, 0.75966],
      "size": [1.51932, 1.9, 1.51932],
      "center": [0, 0, 0]
    },
    "materials": ["tiles"],
    "textures": [
      {"name": "tiles 01.png", "source": "file", "path": "D:\\Models\\tiles 01.png"}
    ],
    "missing_textures": [],
    "uv": {"has_uvs": true, "sets": 1},
    "animations": [],
    "skeleton": {"bones": 0, "skins": 0, "skinned": false},
    "lods": [],
    "nodes": 0,
    "meshes": 0,
    "content_hash": "fnv1a64:56f46ccba82aa018"
  },
  "camera": {"yaw_deg": 26.356, "pitch_deg": 16.616, "zoom": 1, "pan_x": 0, "pan_y": 0},
  "view": {"textures": true, "edges": false}
}
```

- `state`: `empty` (no model/folder), `loading` (workers still parsing/uploading), `ready`, or `error` (with `error` text).
- `faces`: source polygon count before triangulation where known. `quads`: source quad count (`null` for GLB/glTF or when the source is already triangulated; `0` means triangles only). `triangles`: final triangle count.
- `vertices`: expanded vertex count uploaded to the GPU. `parts`: material batches. `textured_parts`: batches that have a loaded texture. `gpu_bytes`: estimated GPU memory for vertex buffers and textures.
- `bounds`: model-space bounding box in source units before viewer normalization (`min`, `max`, `size`, `center`).
- `materials`: material names found in the file (OBJ `newmtl`/`usemtl`, glTF material names, FBX material names).
- `textures`: referenced image entries with `name`, `source` (`file`, `embedded`, or `missing`), and `path` for external files. `missing_textures` lists names that could not be resolved.
- `uv`: `has_uvs` and `sets` (highest UV set count discovered; OBJ is 0/1).
- `animations`: clip/take names found in the file (glTF animations, FBX animation stacks; OBJ is empty).
- `skeleton`: `bones` (glTF unique joints / FBX bones), `skins` (glTF skins / FBX skin deformers), `skinned` (whether any node/mesh references a skin).
- `lods`: node/mesh names matching common `LOD` patterns (hint only, best effort).
- `nodes`, `meshes`: node/mesh counts for glTF/FBX; `0` for OBJ.
- `content_hash`: `fnv1a64:<16 hex>` of the source file bytes; stable across runs and useful for duplicate detection.

## HTTP API

Enabled with `--api` or `--headless`. Base URL: `http://127.0.0.1:17865` (or the port you chose). Requests and responses are JSON except raw PNG screenshots. `Content-Type: application/json; charset=utf-8`. Errors use:

```json
{"error": {"code": "model_loading", "message": "the model is still loading; retry the screenshot"}}
```

| Method and path | Body / query | Response |
|---|---|---|
| `GET /v1/health` (also `/health`) | — | `{"ok":true,"app":"StoneMesh Viewer","version":"0.5.0","api_version":1,"pid":1234}` |
| `GET /v1/info` | — | Current info object shown above. |
| `GET /v1/models` | `?dir=<folder>` optional | Folder listing: `directory`, `current`, `current_index`, `count`, `files[{name,path,size_bytes,current}]`, `directories[{name,path}]`. Without `dir`, lists the open folder. |
| `POST /v1/open` | `{"path":"D:\\Models\\Amphora.obj"}` (file or folder) | Starts loading and returns info immediately with `state:"loading"`. Poll `/v1/info` until `state` is not `loading`. |
| `POST /v1/step` | `{"delta":1}` (default `1`; `-1` previous) | Selects a neighbor model, returns info immediately; poll `/v1/info`. |
| `POST /v1/camera` | `{"preset":"front"}` and/or `{"yaw_deg":45,"pitch_deg":20,"zoom":1.2,"pan_x":0,"pan_y":0,"reset_camera":false}` | Applies camera fields and returns updated info. |
| `POST /v1/view` | `{"textures":true,"edges":false}` | Changes live view flags and returns updated info. |
| `GET /v1/screenshot?...` or `POST /v1/screenshot` | Query parameters or JSON body: `resolution` (`thumb`/`low`/`medium`/`high`, default `low` = 512×512), `width`, `height` (16–4096; 16,777,216 px total max), `preset`, `yaw_deg`, `pitch_deg`, `zoom`, `pan_x`, `pan_y`, `reset_camera`, `textures`, `edges`, `save` (absolute output path) | Without `save`: raw `image/png` (clean model viewport, no UI overlays). With `save`: JSON `{saved,width,height,bytes,mime_type,info}`. Returns `409 model_loading` while loading, `409 no_model` if nothing is open, `422 model_error` if the current model failed. |
| `POST /v1/check_references` | `{"path":"D:\\Models\\hero.obj"}` | External reference report: `{file, format, ok, missing, invalid, reference_count, references[{kind, name, referenced_by, status, resolved}]}`. `status` is `ok`, `missing`, or `invalid`. Works for OBJ (mtllib/MTL `map_Kd`), glTF/GLB (external buffers/images, short buffers), and FBX (external textures). |
| `GET /v1/capabilities` | — | Compare contract and limits: `api_version`, `format_version`, `render_version`, `compare_available`, required `--headless` mode, `framing`, `supported_passes`/`unsupported_passes`, `limits` (size, views, passes, tiles, tolerances, time budget), and feature flags (`return_images_supported=false`, `file_writes=false`, `camera_mutation=false`, `window_mutation=false`). |
| `POST /v1/compare` | `{"reference":"D:\\a.glb","candidate":"D:\\b.glb","framing":"reference","views":[{"yaw_deg":-144,"pitch_deg":23,"zoom":1.27}],"passes":["coverage","depth","base_color"],"size":512,"tile_size":32,"depth_tolerance":0,"color_tolerance":0,"time_budget_ms":20000,"return_images":false}` | Metrics-only headless comparison (visible `--api` returns `409 headless_required`). Response has `schema_version`/`format_version`/`render_version`, `status` (`complete`/`incomplete`/`cancelled`/`error`), `ok`, `qa_status`, `timed_out`, `error`, input identities, frame, per-view metrics/worst tiles, `return_images:false`, `images:[]`, `written_files:[]`. `return_images=true`, unknown passes/framing/fields, and oversized bounds are rejected explicitly. `complete` = HTTP 200; `incomplete` = 422; timed-out `cancelled` = 504; missing D3D11/render failure is structured `incomplete`/`render_failed` with `QA_INCOMPLETE`, never success. |

Notes:

- API screenshot defaults are also low resolution: `512×512` unless `resolution`/`width`/`height` is given. `resolution` sets the base square, then explicit `width`/`height` override individually; for example `resolution=medium&width=640` gives `640×768`.
- Camera fields in a screenshot request move the live camera first, then render. `textures`/`edges` in a screenshot request affect that shot only.
- `save` creates parent directories and returns JSON; omit it when you want raw PNG bytes.
- Opening a model is asynchronous by design so the API never blocks the viewer UI. The MCP tools wait for you; raw HTTP callers should poll `/v1/info`.
- The API is single-writer on the GUI thread. Screenshots are rendered offscreen on the GPU at the requested size and encoded with the built-in Windows WIC PNG encoder.

### curl / PowerShell examples

```powershell
$base = 'http://127.0.0.1:17865'

# 1. Open a model, then poll until state is "ready" (or "error")
curl.exe -s -X POST "$base/v1/open" -H "Content-Type: application/json" `
  -d '{"path":"D:\\Models\\Amphora.obj"}'
curl.exe -s "$base/v1/info"

# 2. Low-res screenshots (default is already 512x512 low)
curl.exe -s -o thumb.png "$base/v1/screenshot?resolution=thumb&preset=front"
curl.exe -s -o low.png "$base/v1/screenshot?preset=default&textures=true"
curl.exe -s -o clay-edges.png "$base/v1/screenshot?preset=right&textures=false&edges=true&zoom=1.3"

# 3. Orbit the live camera
curl.exe -s -X POST "$base/v1/camera" -H "Content-Type: application/json" `
  -d '{"yaw_deg":90,"pitch_deg":15,"zoom":1.2}'

# 4. Save a screenshot and get JSON metadata (including updated info)
curl.exe -s -X POST "$base/v1/screenshot" -H "Content-Type: application/json" `
  -d '{"preset":"back","resolution":"low","save":"C:\\Temp\\back.png"}'
```

A minimal Python polling example (standard library only):

```python
import json, time, urllib.request

BASE = "http://127.0.0.1:17865"
opener = urllib.request.build_opener(urllib.request.ProxyHandler({}))

def call(method, path, body=None):
    data = json.dumps(body).encode() if body is not None else None
    request = urllib.request.Request(
        BASE + path, data=data, method=method,
        headers={"Content-Type": "application/json"} if data else {},
    )
    with opener.open(request, timeout=60) as response:
        return response.read()

call("POST", "/v1/open", {"path": r"D:\Models\Amphora.obj"})
while json.loads(call("GET", "/v1/info"))["state"] == "loading":
    time.sleep(0.05)
png = call("GET", "/v1/screenshot?resolution=low&preset=front")
open("front.png", "wb").write(png)
```

Use `ProxyHandler({})` in local Python clients so system HTTP proxies never intercept loopback requests. `StoneMeshMcp.exe` is a native HTTP client and talks to loopback directly, bypassing system proxies.

## HTTP status codes and error codes

| HTTP | `error.code` examples | Meaning |
|---|---|---|
| `400` | `bad_request`, `invalid_json`, `unsupported_path`, `no_directory` | Bad JSON/parameters/path/folder. |
| `404` | `not_found`, `path_not_found`, `directory_not_found` | Unknown endpoint or missing file/folder. |
| `405` | `method_not_allowed` | Known endpoint, wrong HTTP method. |
| `409` | `no_model`, `no_models`, `model_loading`, `headless_required`, `input_changed`, `cancelled` | Nothing open, folder empty, still loading, visible viewer cannot compare, input file changed during compare, or compare was cancelled; retry/start headless. |
| `422` | `model_error`, `render_failed`, `incomplete`, `limit_exceeded` | Current model failed to parse/upload, compare render/D3D11 failed, comparison incomplete, or a limit was exceeded; see structured `error`/`qa_status`. |
| `503` | `busy` | Bounded API queues are full; retry shortly (`Retry-After`). |
| `504` | `timeout` (structured compare body) | Compare exceeded its time budget; status is `cancelled`, `timed_out:true`, `QA_INCOMPLETE`, never success. |
| `500` | `render_error`, `io_error`, `response_too_large`, `internal_error` | Screenshot rendering/encoding/save failure. |

## Troubleshooting

| Symptom | Fix |
|---|---|
| Tool says port `17865` is in use by another service | It was explicitly configured via `STONEMESH_API_PORT`/`--port`. Pick a free port, or unset it so the MCP server can auto-select one. To attach to a specific viewer, start it with the same port. |
| `StoneMeshViewer.exe was not found` | Build the release binaries, copy both EXEs to `dist\`, or set `STONEMESH_EXE` to the full path of `StoneMeshViewer.exe`. |
| OpenCode does not show the server after editing config | Run `opencode mcp list`; if needed run `opencode reload` or restart OpenCode. The CLI command `opencode mcp add ...` writes the correct config format automatically. |
| Viewer memory stays high after the agent stops using it | Owned viewers stop automatically after 60 seconds idle (`STONEMESH_IDLE_TIMEOUT`). An externally started viewer (for example a visible `--api` window) is never auto-stopped; close it manually or call `close_viewer` only for MCP-owned viewers. |
| Model state stays `error` | The viewer could not parse the file. The `error` field in info has the parser message; try another model. |
| Screenshot returns `model_loading` | Raw HTTP callers must poll `/v1/info` until `state` is `ready`. MCP `open_model` and `take_screenshot` wait automatically. |
| Agent session gets bloated by images | Keep the default `low`, start with `thumb`, use `medium`/`high` only for selected detail, and use `return_image=false`/`return_images=false` with output paths for archives. |
| Want to watch what the agent sees | Launch the viewer yourself with `--api` (visible window) and let MCP attach, or set `STONEMESH_VISIBLE=1` before starting the MCP server. |

## Security notes

- The API listens on `127.0.0.1` only and is disabled unless `--api`/`--headless` is passed. It has no authentication or authorization; any local process/user that can reach the loopback port can open local paths and write screenshots through it. Do not expose it through port forwarding or run it on an untrusted multi-user machine while enabled.
- The viewer and API only read model files; screenshots/contact sheets written through `save`/`output_path`/`output_dir` are the only files created. API `Delete` is not exposed by the HTTP API or MCP. `check_references` only reads and reports; it never modifies or renames files. `compare_models`/`POST /v1/compare` return metrics only (`images:[]`, `written_files:[]`), do not mutate the camera or window, and reject `return_images=true`; compare is headless-only so a user's visible viewer is not used for heavy comparison.
- In the default HTTP mode `StoneMeshMcp.exe` only talks to `http://127.0.0.1` / `localhost` (loopback); with explicit `--transport stdio` it uses only its own child's stdin/stdout pipes. It never opens a listening port itself.
