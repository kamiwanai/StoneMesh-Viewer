# StoneMesh Viewer for Windows 11 x64

StoneMesh Viewer is a portable viewer for FBX, OBJ, GLB, and glTF 2.0 models on Windows 11 x64. It is built with Rust and Direct3D 11.

![StoneMesh Viewer — textured model, folders, thumbnails, and polygon statistics](assets/viewer.png)

## Version 0.7.0 highlights

- Embedded file browser: Enter switches between the 3D view and a DPI-aware thumbnail grid or list; folder sidebar, back/forward history, editable address, search, type filter, sort, selected model information and native file actions.
- Configurable keyboard shortcuts and discoverable rig/animation controls in Settings. Interactive navigation retains camera orbit while fitting the next model independently. MCP/API open and step retain their documented default-camera reset.
- Animated GIF export using the selected clip, current camera or original framing, and named glTF material variants without reloading the scene.
- Bounded pure Rust EXT_meshopt_compression support for compact GLB/glTF in the viewer, rig loader and optional Explorer thumbnail provider.
- Fast model navigation, lazy thumbnails, filename overlay and smoother delete/undo notice.
- F2 rename, familiar Windows copy/cut/paste/undo and file properties controls.
- GLB/glTF rig and skin animation inspection (R); FBX skin animation is not supported. The animation path is opt-in.
- One-click **Open in Blender** with a delayed tooltip, when Blender is installed.
- Pair comparison and report/API workflow with common framing, coverage, depth, color and alpha diagnostics. The direct MCP-to-Viewer stdio transport is opt-in (`--transport stdio`); HTTP is still the default.
- Optional Windows Explorer **GLB thumbnail provider** (`StoneMeshThumb.dll` plus `register.ps1` / `unregister.ps1`). It supports standard and KHR_mesh_quantization positions and bounded EXT_meshopt_compression geometry decoding for compact GLB files, and renders fast geometry-only thumbnails. This is not a full-textured preview pane. Install only if desired using the registration instructions in [shell-thumb/README.md](shell-thumb/README.md); existing file associations are not replaced.

## Running

Download `StoneMeshViewer.exe` from [Releases](https://github.com/kamiwanai/StoneMesh-Viewer/releases) and run it. The single EXE is all you need. No installation or Windows registration is required. Pick a model in the dialog or drag one from Explorer onto the EXE icon.

By default, the interface follows the Windows display language automatically at every launch: Russian on Russian-language Windows, English on every other system. You can override the language in Settings.

To open a model from Explorer, right-click it, choose **Open with**, and select `StoneMeshViewer.exe`. Choose **Just once** if you want to keep your current default app. After the optional registration described below, a separate **Open in StoneMesh Viewer** entry appears in the context menu.

The app lists models in the current folder in natural filename order. Moving past the last model wraps around to the first. The camera retains orbit yaw/pitch and resets fit/zoom and pan for each new scene. Enter toggles the embedded thumbnail file browser in the current folder without changing the selected model or camera. Double-click a model or press Enter/Esc to return to the viewer; Backspace goes to the parent folder. Arrow keys move the selection (Up/Down by one grid row) and the wheel scrolls the browser. Navigate folders from the left places/ancestor sidebar or the back/forward/up toolbar; click the address bar (Ctrl+L) and enter a folder or model path, or click Search (Ctrl+F) and enter a filename filter. Type, sort, direction and grid/list buttons cycle options. The compact browser scales by the monitor DPI, not by screenshot dimensions; resizing changes the visible grid density and sidebar width without zooming the interface. The selected thumbnail shows file size, type and loaded triangle count. New Folder creates a single directory by name. Right-click model tiles or empty space for the relevant file actions, including copy/cut/paste, rename, recycle and properties. The browser shares normal model-file shortcuts and existing delete confirmation. For local troubleshooting, GET /v1/screenshot?browser=true captures the active browser layout without changing camera or showing the window; normal screenshots remain model-only. You can pass a file or folder path as the first argument.

```powershell
.\StoneMeshViewer.exe 'D:\Models\Модель 01.glb'
.\StoneMeshViewer.exe 'D:\Models'
```

| Control | Action |
|---|---|
| Left and Right arrows, wheel over the scene | Previous or next model. The arrow keys can be held down |
| Ctrl + wheel | Zoom. The plain wheel is reserved for browsing |
| Drag with LMB / RMB | Orbit / pan |
| Mouse near the top edge | Show the path, subfolders, and filmstrip. Move the mouse down to hide them |
| Wheel over the filmstrip / folder row | Scroll models / subfolders |
| Click a thumbnail, folder, or Up | Open a model or change directory |
| F1 or gear in the top panel | Settings: display, language, keyboard shortcuts and mouse guide |
| Ctrl + O or Open… | Choose another file |
| C | Show or hide polygon edges over the model |
| V | Toggle textured materials and the grey view |
| R or Rig / animation in the top panel | Open / close the skeleton and animation inspector (GLB / glTF only). The same button is available in Settings → General on narrow windows |
| Space (rig mode) | Play / pause the selected animation |
| [ / ] (rig mode) | Previous / next animation clip. The playback bar also offers clip navigation and seeking |
| P | Open pair comparison |
| B / J (pair mode) | Switch before/after; jump to the worst retained tile |
| F2 / F5 | Rename the selected file / refresh folder |
| Ctrl + C / X / V | Copy / cut / paste files |
| Ctrl + Z | Undo the most recent deletion |
| Enter | Open / close embedded thumbnail file browser |
| Up / Down (browser) | Select model one grid row up / down |
| Backspace (browser) | Parent folder |
| Alt + Enter | File properties |
| Delete | Move the current model to the Recycle Bin after confirmation. The next model opens automatically and a short banner shows which file was moved. Hover the banner to pause its countdown; click Cancel to restore the file |
| Double-click the scene | Toggle between fullscreen and windowed mode |
| Esc | Leave pair/rig mode, or close StoneMesh Viewer in the ordinary view |
| × in the top-right corner of the panel / Alt + F4 | Close StoneMesh Viewer |

Face, quad, and triangle counters are always visible in the lower-left corner. In C mode, OBJ and FBX show the outlines of the original polygons without helper diagonals, while GLB and glTF show triangle edges.

C and V take effect immediately and are saved with the other settings. For OBJ and FBX, polygons are counted before triangulation, including instances. In glTF and GLB, the original quads are unknown, so the viewer shows `n/a (triangulated)` and the scene triangle count. Grey thumbnails are rendered separately from textures. An × inside a thumbnail marks an error, and an ellipsis means loading.

Open Settings with the gear icon or **F1**. The General tab contains display toggles, language, a mouse control guide, and a **Rig / animations** button. Move the pointer to the top edge of the viewer to find this button in the expanded navigation bar; on narrow windows use Settings instead.

- **Polygon edges** and **Textures** apply immediately. **Language** switches between **System**, **English** and **Русский**.
- **Keyboard shortcuts** lists all available commands and their current bindings. Click a changeable row, then press a new combination (letters, digits, bracket keys, Space or F-keys, optionally Ctrl/Shift). Conflicts and reserved keys are rejected; familiar Windows file controls, Esc, arrow navigation and Alt+Enter are fixed. Esc cancels an active capture, and **Reset shortcuts** restores the defaults without changing display settings.
- All changes are saved automatically to `%APPDATA%\StoneMeshViewer\settings.ini`. The table above shows default bindings; use the in-app menu for current bindings. Press Esc or × to close Settings.

The rig inspector is opt-in. Open a loaded GLB/glTF with a skin or clips, activate the rig button, and use the panel's previous/next, play/pause and seeking controls. Esc exits rig mode before closing the viewer. FBX animation is not supported. Select an animated skinned clip and click **Export GIF** below the playback controls. The export uses the current orbit, zoom and pan by default; enable **Base view** to use the same initial camera as a newly loaded model. Choose a .gif destination in Save As. The model-only GIF loops, preserves viewport aspect (long side up to 512px), and samples at up to 12 fps (up to 360 frames; longer clips use fewer samples per second without speeding up playback, maximum 10 minutes). Click the export button again or press Esc to cancel; the original camera and playback state are restored on completion or cancellation. No clipboard or temporary frame images are used. For GLB/glTF with named KHR_materials_variants, the Material dropdown appears in the model/rig viewport: Original plus available variants. Switching updates mapped primitive materials without reloading geometry, while retaining the camera and animation state. Unmapped primitives stay original; invalid mappings fall back to original, including over-budget alternative UV geometry. The active material variant is included in GIF and screenshot exports.
When moving to the 10th model, the 10th starts loading first, followed by the 9th and 11th. Visible thumbnails get the next priority, then the remaining neighbors in distance order. A load already in progress for a needed neighbor continues. Obsolete results are discarded. A call to a third-party decoder that has already started sometimes has to finish on its worker thread.

## Agent access: local API and MCP

StoneMesh Viewer can be used by coding agents (OpenCode, Codex, Claude Code, Cursor, and other MCP clients) as a model-inspection tool: open models or folders, read geometry and asset metadata (bounds, materials, textures/missing textures, UV sets, animations, skeleton, LOD hints, content hash), orbit the camera, toggle textures and polygon edges, capture clean PNG screenshots from different angles, batch-scan folders, render labeled contact sheets, check external reference links after renames or moves, and compare two models headlessly for structured metrics without images or file writes (`compare_models`, backed by `GET /v1/capabilities` + `POST /v1/compare`).

The integration has two parts:

- **Built-in local HTTP API** — opt-in with `--api` (or `--headless`), bound to `127.0.0.1` only. Default port is `17865` (override with `--api-port` or `STONEMESH_API_PORT`).
- **MCP server** — `dist\StoneMeshMcp.exe` (source: [`mcp/src/main.rs`](mcp/src/main.rs)), a small native Rust stdio server with no runtime dependencies beyond Windows and the viewer EXE. It uses about 0.5–0.7 MB of private working set while idle, starts the viewer on demand in hidden headless mode (or attaches to an already running API), stops the viewer after 60 seconds idle (`STONEMESH_IDLE_TIMEOUT`), and exits when the MCP session ends. MCP clients start it automatically when they start, so no separate service or PC-startup task is needed.
- **Optional direct stdio transport** — opt in with `--transport stdio` / `STONEMESH_TRANSPORT=stdio` to have MCP launch its own `StoneMeshViewer.exe --stdio --headless` child over bounded framed stdin/stdout instead of loopback HTTP. The default stays HTTP for MeshPipeline compatibility; see [`mcp/README.md`](mcp/README.md) for the framing, limits, cancellation and shutdown behavior.

```powershell
.\dist\StoneMeshViewer.exe --api                    # visible window + API on 127.0.0.1:17865
.\dist\StoneMeshViewer.exe --api --headless         # API only, hidden background viewer
.\dist\StoneMeshViewer.exe --api --api-port 18000   # custom port
.\dist\StoneMeshViewer.exe --api .\fixtures\Gallery # open a folder immediately
```

### Screenshot resolution for agents

Screenshots default to **low resolution (512×512)** to keep image payloads small and avoid overflowing an agent's context window. Agents choose the detail level per shot:

| `resolution` | Size | Typical use |
|---|---|---|
| `thumb` | 256×256 | Quick silhouette/orientation checks |
| `low` (default) | 512×512 | Normal shape, material, and moderate detail inspection |
| `medium` | 768×768 | Finer details after a low-res look shows where to zoom |
| `high` | 1024×1024 | Rare close inspection |
| custom `width`/`height` | up to 4096 px via API; MCP caps at 2048 px per side by default | Explicit aspect ratios or larger shots |

MCP screenshots can also be saved with `output_path` and `return_image=false` (or `render_views` with `output_dir` and `return_images=false`, or `contact_sheet` with `output_path` and `return_image=false`) so images go to disk without entering the conversation context. The same `resolution` presets work in the HTTP API (`GET /v1/screenshot?resolution=thumb&preset=front`); avoid Full HD/2K unless actually needed. For bulk work, `scan_folder` returns per-model metadata, failures, and duplicate content hashes, while `contact_sheet` composes one labeled thumbnail grid for a folder and `check_references` validates sidecar links after renames.

### MCP installation

Replace `C:\Tools\StoneMesh Viewer` with the absolute path to this repository/install folder. Only the two EXEs are needed: `StoneMeshMcp.exe` and `StoneMeshViewer.exe`. Set `STONEMESH_EXE` if `StoneMeshViewer.exe` is not next to `StoneMeshMcp.exe`.

**OpenCode** — add it once to the global config (or drop `--global` to write the project config):

```powershell
opencode mcp add stonemesh-viewer --global `
  --env 'STONEMESH_EXE=C:\Tools\StoneMesh Viewer\dist\StoneMeshViewer.exe' `
  -- 'C:\Tools\StoneMesh Viewer\dist\StoneMeshMcp.exe'
opencode mcp list
```

OpenCode starts the MCP server with itself and reloads live; in OpenCode 2.x the entry is stored under `mcp.servers.stonemesh-viewer` in `~/.config/opencode/opencode.json`. Older OpenCode versions accept the entry directly under `mcp` — see [`mcp/README.md`](mcp/README.md) for the JSON form.

**Codex CLI** — `~/.codex/config.toml` (`C:\Users\<you>\.codex\config.toml`):

```toml
[mcp_servers.stonemesh-viewer]
command = 'C:\Tools\StoneMesh Viewer\dist\StoneMeshMcp.exe'
env = { STONEMESH_EXE = 'C:\Tools\StoneMesh Viewer\dist\StoneMeshViewer.exe' }
startup_timeout_sec = 30
tool_timeout_sec = 120
```

Full instructions, Claude Code/Claude Desktop/Cursor snippets, environment variables, MCP tool reference, HTTP API reference, and troubleshooting are in [`mcp/README.md`](mcp/README.md). Ready-to-paste agent instructions and screenshot-resolution rules are in [`mcp/AGENT_INSTRUCTIONS.md`](mcp/AGENT_INSTRUCTIONS.md).

### HTTP API overview

When enabled, the API lives at `http://127.0.0.1:17865` (or the chosen port):

| Endpoint | Purpose |
|---|---|
| `GET /v1/health` | Check that the viewer API is alive. |
| `GET /v1/info` | Current state, file/folder, model stats, camera, and view flags. |
| `GET /v1/models?dir=<folder>` | List supported models and subfolders. |
| `POST /v1/open` `{"path":"..."}` | Open a model or folder (returns `loading`; poll `/v1/info`). |
| `POST /v1/step` `{"delta":1}` | Open the next/previous model in the current folder. |
| `POST /v1/camera` | Set `preset`, `yaw_deg`, `pitch_deg`, `zoom`, `pan_x`, `pan_y`, `reset_camera`. |
| `POST /v1/view` | Set `textures` and/or `edges` for the live view. |
| `GET/POST /v1/screenshot` | Return a clean PNG (`resolution`/`width`/`height`/camera/flags), or save it and return JSON when `save` is given. |
| `POST /v1/check_references` `{"path":"..."}` | Check external references (OBJ mtllib/MTL textures, glTF/GLB buffers/images, FBX textures) and report ok/missing/invalid. |
| `GET /v1/capabilities` | Compare contract/version negotiation view: supported passes, `--headless` requirement, bounds, feature flags (no images/writes). |
| `POST /v1/compare` | Headless-only metrics comparison of `reference` and `candidate` using a shared reference frame; returns structured complete/incomplete/cancelled/error status and worst tiles, no PNG/images, no writes. Visible `--api` rejects with `headless_required`. |

```powershell
curl.exe http://127.0.0.1:17865/v1/health
curl.exe -s -X POST http://127.0.0.1:17865/v1/open -H "Content-Type: application/json" -d '{"path":"D:\\Models\\Amphora.obj"}'
curl.exe -s -o thumb.png "http://127.0.0.1:17865/v1/screenshot?resolution=thumb&preset=front"
curl.exe -s -o low.png "http://127.0.0.1:17865/v1/screenshot?preset=default"
```

## Registration and removal

If you have the source tree, you can add StoneMesh Viewer to the **Open with** list and add a separate **Open in StoneMesh Viewer** entry to the context menu for the current user. Place the EXE in `dist` and run the needed PowerShell command from the project root.

```powershell
.\OpenWith.ps1 Check     # Check Windows registration and the current handler
.\OpenWith.ps1 Remove    # Remove the StoneMesh Viewer registration
.\OpenWith.ps1 Install   # Register again
```

The script uses only the `HKCU\Software\Classes\Applications\StoneMeshViewer.exe` branch and the `HKCU\Software\Classes\SystemFileAssociations\<extension>\shell\StoneMeshViewer` keys for `.fbx`, `.obj`, `.glb`, and `.gltf`. It stores the path to the EXE and removes only its own values when they match the expected values. Keep the `tools` folder with the Windows Shell check next to it. Before moving or deleting the project, run Remove from the old location first. Then you can delete the application files. Administrator rights, changing the default app, and Windows thumbnail extensions are not required.

The context-menu label follows the Windows UI language when the script runs: **Open in StoneMesh Viewer** in English or **Открыть в StoneMesh Viewer** in Russian.

The registry command points directly to `dist\StoneMeshViewer.exe`. After rebuilding, just replace that file—Explorer launches the fresh binary without reinstalling. If you move the project to another directory, run Remove from the old location and Install from the new one.

On Windows 11, the separate **Open in StoneMesh Viewer** entry appears in the classic context menu—choose **Show more options** to see it. An entry in the new main Windows 11 menu requires a packaged MSIX app with `IExplorerCommand` and signing, so it is not used here: registration stays portable and is updated by replacing a single EXE.

## Building from source

A Windows x64 build requires Rust GNU and `llvm-rc.exe` from LLVM on PATH. The build script also uses the system `cvtres.exe` from .NET Framework 4.x. These tools are needed only by the developer.

```powershell
rustup toolchain install stable-x86_64-pc-windows-gnu
cargo +stable-x86_64-pc-windows-gnu test --release --locked
cargo +stable-x86_64-pc-windows-gnu build --release --locked
New-Item -ItemType Directory -Force dist | Out-Null
Copy-Item .\target\release\StoneMeshViewer.exe .\dist\StoneMeshViewer.exe
Copy-Item .\target\release\StoneMeshMcp.exe .\dist\StoneMeshMcp.exe
```

An icon in ten sizes, version information, and third-party notices are embedded into the EXE. The finished `assets/StoneMeshViewer.ico` is included in the repository. To recreate it from `assets/232.png`, run `.\tools\Make-Icon.ps1` before building.

UI checks require Python and Pillow. Run `python tools/samples.py`, then `python tools/check.py` and `python tools/jump.py`. The tests generate samples in `fixtures` and save results in `logs`.

## Limitations

- Static view, hardware Direct3D 11 feature level 11_0. Base color and diffuse textures are displayed. GLB/glTF skin animation and skeleton inspection are supported in the opt-in rig mode. FBX animation, full PBR and correct transparent surface sorting are not supported. V helps inspect the shape.
- FBX support is limited to what fbx-rs can do. For some non-ASCII properties, a metadata copy is reparsed with characters replaced. Dedicated texture filename nodes are preserved. Concave OBJ polygons may display inaccurately. Quantized coordinates and UVs (`KHR_mesh_quantization`), base texture transforms (`KHR_texture_transform`), and WebP (`EXT_texture_webp`) are supported. GLB/glTF `EXT_meshopt_compression` is supported by the viewer (including its rig loader and in-app thumbnails) through bounded pure Rust decoding. The separate Explorer thumbnail provider also supports bounded EXT_meshopt_compression POSITION/index decoding; oversized or malformed files fall back to ordinary icons. Draco is not supported.
- Model limit is 256 MiB and 12 million vertices after expansion. Above the limit, OBJ/FBX geometry may be incomplete or loading may fail. External resources are resolved through relative local paths. The WebP decoder is built in. Other image formats use Windows WIC codecs. Per-image limits are 64 MiB of input and 70 million pixels. On load, the longest side is scaled down to 2048 pixels. A missing texture leaves the geometry visible.
- Four loader threads. Two are reserved for the selected model, including repeated navigation during loading. The others prepare neighbors and thumbnails. The ready-scene cache is limited to 32 entries and 512 MiB, estimated from buffer and texture sizes. Temporary decoder and driver memory and up to 256 thumbnails are accounted for separately. Directory reads and sorting are synchronous. Very large directories or models, or slow storage, may cause delays.
- The app does not modify model files; Delete only moves the current model to the Recycle Bin after confirmation. Untrusted files still carry parser bugs and resource exhaustion risks. There is no per-file process isolation. The HTTP API is enabled only with `--api`/`--headless`, listens on `127.0.0.1` without authentication, and is intended for local agent tools only.

Dependency licenses are listed in [THIRD-PARTY.txt](THIRD-PARTY.txt).
