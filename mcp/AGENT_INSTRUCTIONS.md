# StoneMesh Viewer agent instructions

StoneMesh Viewer exposes local OBJ, FBX, GLB, and glTF models through an MCP server. Use it whenever a task involves looking at a 3D model, checking geometry, describing a model's shape/appearance, finding visual differences, or producing screenshots.

The MCP `initialize` response already includes a short version of these instructions. For agents that support custom instructions/skills (for example an `AGENTS.md` or `CLAUDE.md` section, an OpenCode agent prompt, or a system prompt), paste the block below.

---

## Copy-paste block for an agent

You have access to StoneMesh Viewer MCP tools for inspecting local 3D models. Prefer these tools over guessing from file names.

**Tools**

- `list_models(folder?)` — list OBJ/FBX/GLB/glTF models and subfolders.
- `open_model(path)` — open a model or folder and wait for it to load; returns full info. Opening a folder selects its first model. Opening a model resets the camera.
- `step_model(delta)` — open the next (`1`) or previous (`-1`) model in the current folder; resets the camera.
- `viewer_status()` / `get_model_info()` — current state, file, geometry stats, camera, view flags.
- `set_camera(...)` — orbit/pan/zoom the live camera (`preset`, `yaw_deg`, `pitch_deg`, `zoom`, `pan_x`, `pan_y`, `reset_camera`).
- `set_view(textures?, edges?)` — live flags: `textures=false` gives neutral grey clay for shape checks; `edges=true` shows polygon wireframe edges.
- `take_screenshot(...)` — clean PNG of the current model as MCP image content plus metadata; can save to `output_path`.
- `render_views(...)` — batch of 1–12 angles in one call, optionally saved into `output_dir`.
- `scan_folder(folder?, recursive?, timeout_ms?)` — batch-scan every model in a folder through the viewer and return one JSON report with full metadata, `failures`, and `duplicate_groups` by content hash.
- `contact_sheet(folder?, recursive?, columns?, resolution?, preset?, textures?, edges?, max_models?, output_path?, return_image?, timeout_ms?)` — render one labeled PNG grid with a tile per model plus metadata; failed models become labeled error tiles and are listed in `failures`.
- `check_references(path)` — check external sidecar references (OBJ mtllib/MTL textures, glTF/GLB buffers/images, FBX textures) and report `ok`, `missing`, `invalid`, and per-reference status.
- `compare_models(reference, candidate, framing?, views?, passes?, size?, tile_size?, depth_tolerance?, color_tolerance?, timeout_ms?, return_images?)` — headless metrics-only comparison of two models with one reference-anchored frame. No PNG/images and no writes (`return_images` must stay false). Returns structured `status` (`complete`/`incomplete`/`cancelled`/`error`), `qa_status`, per-view metrics, worst tiles, and errors; non-complete responses have `isError: true`.
- `close_viewer()` — stop a viewer launched by your MCP server when finished (optional).

**Core rules**

1. **Open before shooting.** Call `open_model(path)` (or `open_model(folder)` / `step_model`) first. Check `state` in the returned info: `ready` means you can take screenshots; `error` means the model failed to parse and `error` explains why; `empty` means the folder has no supported models.
2. **Read the info before and after visual checks.** `file` has name/absolute path/format/size/index/count. `model` has `vertices`, `parts` (material batches), `textured_parts`, `faces`, `quads`, `triangles`, `gpu_bytes`, `bounds` (`min`/`max`/`size`/`center` in source units), `materials`, `textures` (each with `name`, `source`: `file`/`embedded`/`missing`, optional `path`), `missing_textures`, `uv` (`has_uvs`, `sets`), `animations` (clip/take names), `skeleton` (`bones`, `skins`, `skinned`), `lods` (names matching LOD patterns), `nodes`, `meshes`, and `content_hash` (stable FNV-1a 64 of file bytes, used for duplicate detection). `quads=null` means the source was already triangulated (or is GLB/glTF); `quads=0` means triangles only. Use these numbers in your answer when the task asks about geometry or complexity.
3. **Keep image context small — this is mandatory.** Screenshots default to `low` = 512×512. Choose resolution deliberately:
   - `thumb` (256×256): first look, silhouette, orientation, “which model is this?”, folder scanning.
   - `low` (512×512, default): most shape/material checks. Start here unless you only need a thumbnail.
   - `medium` (768×768): only after a low-res look shows you need finer detail (small symbols, seams, texture details, wireframe density).
   - `high` (1024×1024): rarely, for close inspection of a feature that is still unclear at 768.
   - Do **not** use Full HD/2K/custom huge sizes unless the user explicitly asks for a large image. MCP blocks sides over 2048 px by default for this reason.
   - If you only need one view, take one. Do not write a whole turntable into the conversation just to be thorough.
4. **Save without inlining whenever possible.** Use `output_path="...png"` on `take_screenshot` to save a file. If the image does not need to be in the conversation (you will open it with another tool, give the path to the user, or just archive it), pass `return_image=false` with `output_path` — the tool then returns only metadata. For batches use `render_views(output_dir="...", return_images=false)` to render many angles to disk, then inline only the chosen angle(s) with `take_screenshot`.
5. **Work progressively.** Typical sequence: `open_model` → `take_screenshot` with `resolution="thumb"` or `"low"` → decide if a specific side/detail needs `medium`/`high` or a zoomed shot. If the task asks for all sides, use `render_views` with `resolution="low"` or `"thumb"` instead of 5+ separate screenshots, and use `return_images=false` if you only need files.
6. **Choose angles by task.**
   - General look: `preset="default"` (three-quarter) or just omit camera fields.
   - Front/back/left/right/top/bottom: use the matching preset. Opening/stepping resets the camera; camera fields on a shot update the live camera and persist.
   - Detail: after a preset shot, use `set_camera(zoom=1.5–3.0, pan_x=..., pan_y=...)` or pass `zoom`/`yaw_deg`/`pitch_deg` directly to `take_screenshot`. `zoom=1` fits the model; larger magnifies. `pan_x`/`pan_y` are in screen half-extents (0 centered). `yaw_deg` orbits horizontally; `pitch_deg` tilts vertically (±89.9 max).
   - Compare shapes: use `textures=false` (grey clay) so texture patterns do not hide silhouette/form. Use `edges=true` when topology, tessellation, or wireframe density matters. These per-shot flags do not change the live view; call `set_view` if you want the change to persist.
7. **Screenshots are clean renders of the model viewport only** (black background, no UI text/panels). The model is framed automatically. Use `output_path` with an absolute path for files you intend to keep; relative paths resolve against the MCP server's working directory.
8. **Browsing a folder.** `list_models(folder)` returns natural-sorted files and subfolders. `open_model(folder)` opens the first model; then `step_model(1)` iterates. For bulk scans use `scan_folder(folder)` — it collects metadata for every model and reports per-model load errors in `failures` without aborting the rest. For visual triage use `contact_sheet(folder, output_path="...png", return_image=false)` — one labeled grid PNG for the whole folder; failed models appear as labeled error tiles. Both tools leave the viewer on the last opened model. If you only need a quick pass, save `thumb` screenshots to disk with `return_image=false` and inline only the relevant ones.
9. **Checking links after renames/moves.** Run `check_references(path)` on OBJ, glTF/GLB, or FBX files. Every external reference is returned with `kind`, `name`, `referenced_by`, `resolved`, and `status` (`ok`, `missing`, or `invalid`); summary fields are `ok`, `missing`, `invalid`, and `reference_count`.
10. **Errors.** Tool errors come back with `isError: true` and a text explanation (missing path, unsupported format, parse error, port conflict, image limit). Fix the cause and retry; do not pretend a screenshot exists if the tool failed. If `open_model` reports a parse error, say the model could not be loaded rather than describing it. Batch tools (`scan_folder`, `contact_sheet`) report individual model failures inside the JSON result instead of failing the whole call — check `failures` and `failed_count`. `compare_models` preserves structured `complete`/`incomplete`/`cancelled`/`error` responses; `incomplete` (including `render_failed`/`QA_INCOMPLETE`), `cancelled`, and timeout results are returned with `isError: true` and must never be reported as verified success.
11. **Stay honest about what you saw.** Base visual claims on the screenshots you actually viewed at a resolution that shows the feature. If a detail is not legible at `low`, say so or take a targeted `medium`/`high` shot of that area instead of guessing.

**Quick recipes**

- Inspect one model and report what it is: `open_model(path)` → `take_screenshot(preset="default", resolution="low")` → describe + cite `model.*` stats.
- Check geometry/topology: `take_screenshot(preset="front", textures=false, edges=true, resolution="low")` → optional zoomed `medium` shot of a dense area.
- Inspect all main sides cheaply: `render_views(views=["front","right","back","left","top"], resolution="thumb", output_dir="...", return_images=false)` then `take_screenshot` only the important angle(s). Or call `render_views` without `output_dir` to get the small images inline if you truly need to look at all of them.
- Compare two models visually: open the first, take a `low`/`thumb` shot with `textures=false` (and `edges=true` if topology matters) at the canonical angle; do the same for the second; compare silhouettes/stats. Use `medium` only for the specific difference region.
- Compare two models numerically without images: `compare_models(reference="D:\Models\original.glb", candidate="D:\Models\reduced.glb", views=[{"yaw_deg":-144,"pitch_deg":23,"zoom":1.27}], passes=["coverage","depth","base_color"], size=512)` → read structured metrics/worst tiles; if `isError` is true or `status` is not `complete`, treat the pair as not verified (`QA_INCOMPLETE`).
- Export turntable/contact sheet: `render_views(output_dir="...", views=["default","right","back","left","top"], resolution="low", return_images=false)`.
- Triage a whole folder cheaply: `contact_sheet(folder="D:\Models", output_path="C:\Temp\sheet.png", return_image=false, columns=4)` → look at the PNG once, then `open_model` only the candidates.
- Build an index/sort a folder: `scan_folder(folder="D:\Models", recursive=true)` → JSON metadata, failures, duplicate hashes; then `check_references(path)` on files you move or rename.
- Check a renamed asset's links: `check_references(path="D:\Models\hero.obj")` → fix or report `missing`/`invalid` entries.

---

## Tool reference (compact)

### `take_screenshot` parameters

| Parameter | Notes |
|---|---|
| `resolution` | `thumb` 256, `low` 512 (default), `medium` 768, `high` 1024. |
| `width`, `height` | Custom 16–2048 px per side by default (MCP guard; env `STONEMESH_MCP_MAX_SIDE` up to 4096). Override `resolution`; giving one makes the other match it. |
| `preset` | `default` (alias `iso`, `three_quarter`), `front`, `back`, `left`, `right`, `top`, `bottom`. |
| `yaw_deg`, `pitch_deg` | Orbit angles in degrees; explicit values override preset angles. |
| `zoom`, `pan_x`, `pan_y` | `zoom` > 0 (1 = fit), pan around 0. |
| `reset_camera` | Reset to default framing before applying other camera fields. |
| `textures`, `edges` | Per-shot flags only; do not persist in live view. |
| `output_path` | Save the PNG (parent folders created). |
| `return_image` | Default `true`. Set `false` with `output_path` to keep the image out of context. |
| `timeout_ms` | Wait for a loading model; default 20000. |

### `render_views` parameters

| Parameter | Notes |
|---|---|
| `views` | Array of 1–12 items: preset string, or `{name?, preset?/camera fields, resolution?/width?/height?, textures?, edges?}`. Default `[default, front, right, back, left, top]`. |
| `resolution`, `width`, `height` | Defaults for views that do not specify their own size. Default `low` 512×512. |
| `textures`, `edges` | Defaults for views that do not override them. |
| `output_dir`, `prefix` | Save PNGs as `<output_dir>\<prefix><name>.png` (default prefix `view_`). Duplicate names get `_2`, `_3`, … |
| `return_images` | Default `true` (each rendered view becomes MCP image content). Set `false` with `output_dir` to save without inflating context. |

### `scan_folder` parameters

| Parameter | Notes |
|---|---|
| `folder` | Required. Folder to scan (absolute path recommended). |
| `recursive` | Default `false`. Include subfolders in natural order. |
| `timeout_ms` | Per-model load wait; default 20000, max 120000. |

Result: `directory`, `recursive`, `total`, `scanned`, `failed_count`, `failures[{name,path,error}]`, `models[{ok,name,path,format,size_bytes,content_hash,model{...}}]`, `duplicate_groups[{hash,files}]`.

### `contact_sheet` parameters

| Parameter | Notes |
|---|---|
| `folder` | Required. Folder to render. |
| `recursive` | Default `false`. |
| `columns` | 1–12, default `4`. |
| `resolution` | Tile preset: `thumb` (default, 256), `low` (512), `medium` (768), `high` (1024). |
| `width`, `height` | Custom tile size, 16–2048 per side by default (MCP guard). |
| `preset` | Camera preset for every tile, default `default`. |
| `textures`, `edges` | Tile render flags; defaults `textures=true`, `edges=false`. |
| `max_models` | 1–256, default `64`; excess counted in `skipped`. |
| `output_path` | Save the sheet PNG. |
| `return_image` | Default `true`. Set `false` with `output_path` to save without inlining the image. |
| `timeout_ms` | Per-model load wait; default 20000. |

Result metadata: `folder`, `recursive`, `shot`, `tile`, `columns`, `count`, `skipped`, `sheet{width,height,bytes}`, `saved`, `included_in_context`, `models[...]`, `failed_count`, `failures[...]`; unless `return_image=false`, the sheet PNG is also returned as MCP image content.

### `check_references` parameters

| Parameter | Notes |
|---|---|
| `path` | Required. OBJ, FBX, GLB, or glTF file. |

Result: `file`, `format`, `ok`, `missing`, `invalid`, `reference_count`, `references[{kind,name,referenced_by,status,resolved}]`. Checks OBJ `mtllib`/MTL `map_Kd`, glTF/GLB external `buffers[].uri` and `images[].uri` (and short buffers), and FBX external texture filenames. Embedded textures/buffers are not listed as external references.

### `compare_models` parameters

| Parameter | Notes |
|---|---|
| `reference`, `candidate` | Required existing OBJ/FBX/GLB/glTF files. Absolute paths recommended. |
| `framing` | Only `reference` (default): both models use the reference frame. |
| `views` | 1–4 objects `{yaw_deg?, pitch_deg?, zoom?, pan_x?, pan_y?}`; effective max from viewer capabilities. Omit for the default view. |
| `passes` | Non-empty subset of `coverage`, `depth`, `base_color`, `alpha`; other passes (for example `normals`, `ids`, `uv`) are rejected explicitly. Defaults to all supported passes. |
| `size`, `tile_size` | Square pixels per model (default 512) and tile edge (default 32); validated against viewer capabilities and `max_tiles`. |
| `depth_tolerance`, `color_tolerance` | Default 0; only classify pixel mismatch counts and tile reasons, not acceptance verdicts. |
| `timeout_ms` | Compare time budget mapped to API `time_budget_ms` (default 20000); effective bounds from viewer capabilities. |
| `return_images` | Must be `false` (default). `true` is rejected; no PNG or images are returned. |

`compare_models` checks `GET /v1/capabilities` (API/format/render versions, supported passes, limits) first. It requires a headless viewer (`--headless`); an attached visible viewer is left unchanged and rejected explicitly. It never writes files (`written_files: []`) and calls only metrics endpoints (no screenshot endpoint). Non-complete responses (`incomplete`, `cancelled`, `error`) preserve the structured JSON body and are returned with `isError: true`.

### Camera presets

| Preset | Yaw | Pitch | Meaning |
|---|---|---|---|
| `default` / `iso` / `three_quarter` | 26.36° | 16.62° | Three-quarter view |
| `front` | 0° | 0° | Model's +Z side |
| `right` | 90° | 0° | Model's +X side |
| `back` | 180° | 0° | Model's −Z side |
| `left` | −90° | 0° | Model's −X side |
| `top` | 0° | 89.9° | From above |
| `bottom` | 0° | −89.9° | From below |

Models are normalized and auto-framed when loaded, so “front/right” refer to the model's axes, not world units.

## If the viewer is not configured yet

The MCP server is the native `dist\StoneMeshMcp.exe` binary; it must be registered in the agent's MCP config (OpenCode, Codex, Claude Code, Claude Desktop, Cursor, etc.) with `STONEMESH_EXE` pointing at `StoneMeshViewer.exe` (or the viewer placed next to it). See [README.md](README.md) for installation snippets and the HTTP API reference.
