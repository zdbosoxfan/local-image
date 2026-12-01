//! The MCP server (rmcp). Tool names use `snake_case` with underscores (dots
//! are not valid in every client's tool-name grammar).

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};

use base64::Engine as _;
use rmcp::handler::server::router::tool::{ToolRoute, ToolRouter};
use rmcp::handler::server::tool::ToolCallContext;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{CallToolResponse, CallToolResult, ContentBlock as Content, Tool, ToolAnnotations};
use rmcp::{ErrorData as McpError, ServerHandler, ServiceExt, tool, tool_handler, tool_router};
use schemars::JsonSchema;
use serde::Deserialize;
use serde_json::{Value, json};

use crate::bridge::{BridgeClient, BridgePolicy};
use crate::budgets::{BatchReplyBudget, MAX_PREVIEW_SIDE, check_png, json_bytes};
use crate::headless::Headless;
use crate::library::tools::{self as library_tools, LibraryReply};
use crate::library::{LibraryFs, LibraryHeadless};
use crate::security::MAX_BATCH_STEPS;
use crate::{AuthorizedWorkspace, AutomationError, files};

/// Where tools are executed.
pub enum Backend {
    /// In-process engine session.
    Headless(Arc<Mutex<Headless>>),
    /// A running desktop app reached over the control protocol.
    Bridge(Arc<BridgeClient>),
}

#[derive(Clone)]
pub struct PhotocraftMcp {
    backend: Arc<Backend>,
    /// The Library session behind the `library_*` tools (created on first use).
    library: Arc<LibraryCell>,
    tool_router: ToolRouter<Self>,
}

/// The Library half of the server: its filesystem policy (`None`: unavailable, bridge mode) and
/// the session, created on the first Library tool call so editor-only clients never pay for it.
struct LibraryCell {
    policy: Option<LibraryFs>,
    session: Mutex<Option<LibraryHeadless>>,
    /// `--allow-destructive`: commands that cannot be undone run on an untrusted session.
    allow_destructive: AtomicBool,
}

impl LibraryCell {
    fn new(policy: Option<LibraryFs>) -> Arc<Self> {
        Arc::new(Self { policy, session: Mutex::new(None), allow_destructive: AtomicBool::new(false) })
    }
}

const LIBRARY_NEEDS_HEADLESS: &str = "the `library_*` tools run on a headless Library session; the desktop app's control channel \
    does not expose its Library yet. Run `local-image-cli mcp` without --bridge (with --automation-read-root / \
    --automation-write-root for files)";

// Parameters

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct DocIndex {
    /// Document index from `session_list` (default: the active document).
    #[serde(default)]
    pub index: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct OpenParams {
    /// Forward-slash relative path beneath the configured automation read root.
    pub path: String,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct NewParams {
    #[serde(default)]
    pub width: Option<u32>,
    #[serde(default)]
    pub height: Option<u32>,
    /// rgb | gray | cmyk | lab
    #[serde(default)]
    pub mode: Option<String>,
    /// 8 | 16 | 32
    #[serde(default)]
    pub depth: Option<u32>,
    /// white | black | transparent | #rrggbb
    #[serde(default)]
    pub background: Option<String>,
    #[serde(default)]
    pub name: Option<String>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct SaveParams {
    /// Forward-slash relative target beneath the configured automation write root.
    /// The extension selects the format. Omit to write back to the document's own file, which
    /// works only for a PSD, PSB or .pcraft file kept in its own format; any other save needs
    /// `path`, so a flattened or converted copy never replaces the opened file.
    #[serde(default)]
    pub path: Option<String>,
    /// Format override as an extension (pcraft, psd, png, jpg, tif, webp, exr, …).
    #[serde(default)]
    pub format: Option<String>,
    /// JPEG or WebP quality 1..100. A WebP saved with a quality is lossy; without one it is lossless.
    #[serde(default)]
    pub quality: Option<u8>,
    /// TIFF: keep the layers (Photoshop layer data). Off by default: a flat TIFF.
    #[serde(default, rename = "tiffLayers")]
    pub tiff_layers: bool,
    /// TIFF: image compression, "none", "lzw" or "zip" (the default).
    #[serde(default, rename = "tiffCompression")]
    pub tiff_compression: Option<String>,
    /// TIFF: Save Transparency. Off composites the image over white; unset or on keeps the
    /// transparency.
    #[serde(default, rename = "tiffTransparency")]
    pub tiff_transparency: Option<bool>,
    /// TIFF: Save Image Pyramid, half-size copies after the full image.
    #[serde(default, rename = "tiffPyramid")]
    pub tiff_pyramid: bool,
    #[serde(default)]
    pub index: Option<usize>,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct PreviewParams {
    #[serde(default)]
    pub index: Option<usize>,
    /// Longest side of a headless preview (default 1024, maximum 2048).
    /// Zero requests full size within that ceiling. Bridge mode returns the window screenshot.
    #[serde(default)]
    pub max_side: Option<u32>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SelectParams {
    pub index: usize,
}

#[derive(Debug, Default, Deserialize, JsonSchema)]
pub struct ListParams {
    /// Only commands whose id or label contains this text (case-insensitive).
    #[serde(default)]
    pub filter: Option<String>,
    /// Only commands that can run right now.
    #[serde(default)]
    pub enabled_only: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunParams {
    /// Command id, e.g. `layer.new.layer`, `filter.blur.gaussianBlur`.
    pub id: String,
    /// Command parameters as a JSON object (see the `params` doc in `command_list`).
    #[serde(default)]
    pub params: Option<Value>,
    /// Wait for a long command (filters, Content-Aware Fill, Photomerge, …) to finish (default
    /// true). With false it runs as a background job and the result is `{"job": id}`: poll it
    /// with `jobs_list`, stop it with `jobs_cancel`.
    #[serde(default)]
    pub wait: Option<bool>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct JobCancelParams {
    /// The job id from `command_run` / `jobs_list` (omit to cancel every running job).
    #[serde(default)]
    pub job: Option<u64>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct BatchParams {
    /// Commands to run in order: `[{"id": "layer.new.layer", "params": {"name": "Ink"}}, …]`. A
    /// step with `"wait": false` starts a long command as a background job (its result is
    /// `{"job": id}`, as in `command_run`); later steps that edit the same document fail until
    /// the job ends.
    pub steps: Vec<RunParams>,
    /// Stop at the first failing step (default true).
    #[serde(default)]
    pub stop_on_error: Option<bool>,
}

/// Strict: an argument the tool doesn't forward is an error, not silently dropped.
#[derive(Debug, Deserialize, JsonSchema)]
#[serde(deny_unknown_fields)]
pub struct PointerParams {
    /// Events in document coordinates: `[{"kind":"down|move|up","x":..,"y":..,"pressure":..}]`.
    pub events: Vec<Value>,
    /// Modifier keys, e.g. `{"shift":true}` (also `alt`, `command`, `ctrl`, `space`).
    #[serde(default)]
    pub modifiers: Option<Value>,
    /// Mouse button: `left` (default), or `right` / `secondary`: with the Move tool or
    /// `{"command":true}` it opens the canvas layer menu, with a painting tool the Brush Preset
    /// picker.
    #[serde(default)]
    pub button: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct MenuParams {
    /// Menu item / command id.
    pub id: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct UiSetParams {
    /// Fields for the control method `ui.set`: tool, panels, dock, dockTabs, dockWidth, maskTarget,
    /// vectorMaskTarget, selectionMode, zoom, center, fit, theme (pro, proMedium, studio,
    /// studioLight, classic), brushSection, brushTab, brushesView, brushSize. Other fields are an
    /// error.
    pub fields: Value,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ControlParams {
    /// Any control-protocol method, e.g. `ui.dialog.open`.
    pub method: String,
    #[serde(default)]
    pub params: Option<Value>,
}

// Helpers

fn ok_json(v: &Value) -> CallToolResult {
    let text = match json_bytes(v).and_then(|bytes| String::from_utf8(bytes).map_err(|error| AutomationError::Other(error.to_string()))) {
        Ok(text) => text,
        Err(error) => return fail(format!("{error}; operation may have completed")),
    };
    bounded_tool_result(CallToolResult::success(vec![Content::text(text)]))
}

fn bounded_tool_result(result: CallToolResult) -> CallToolResult {
    match json_bytes(&result) {
        Ok(_) => result,
        Err(error) => fail(format!("{error}; operation may have completed")),
    }
}

fn fail(e: impl std::fmt::Display) -> CallToolResult {
    let result = CallToolResult::error(vec![Content::text(e.to_string())]);
    if json_bytes(&result).is_err() {
        return CallToolResult::error(vec![Content::text("response budget exceeded; operation may have completed")]);
    }
    result
}

/// Neither backend took the call. The backend is always headless or a bridge, so this only
/// guards against a future backend kind.
fn no_backend() -> CallToolResult {
    fail("internal error: no headless session or app bridge")
}

fn png_result(png: &[u8], note: String) -> CallToolResult {
    image_result(png, "image/png", note)
}

/// An encoded image (PNG or JPEG) plus a text note, within the PNG and response budgets.
fn image_result(bytes: &[u8], mime: &str, note: String) -> CallToolResult {
    if let Err(error) = check_png(bytes.len()) {
        return fail(error);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    bounded_tool_result(CallToolResult::success(vec![Content::image(b64, mime), Content::text(note)]))
}

/// One `library_*` tool as a route on the shared router. The definitions (names, descriptions,
/// JSON schemas) come from [`library_tools::tool_definitions`].
fn library_route(def: &Value) -> ToolRoute<PhotocraftMcp> {
    let name = def["name"].as_str().unwrap_or_default().to_owned();
    let schema = def["inputSchema"].as_object().cloned().unwrap_or_default();
    let mut tool = Tool::new(name.clone(), def["description"].as_str().unwrap_or_default().to_owned(), Arc::new(schema))
        .with_title(def["title"].as_str().unwrap_or_default());
    if let Ok(annotations) = serde_json::from_value::<ToolAnnotations>(def["annotations"].clone()) {
        tool = tool.with_annotations(annotations);
    }
    ToolRoute::new_dyn(tool, move |ctx| library_call(ctx, name.clone()))
}

type ToolFuture<'a> = std::pin::Pin<Box<dyn std::future::Future<Output = Result<CallToolResponse, McpError>> + Send + 'a>>;

fn library_call(ctx: ToolCallContext<'_, PhotocraftMcp>, name: String) -> ToolFuture<'_> {
    Box::pin(async move {
        let args = ctx.arguments.map(Value::Object).unwrap_or_else(|| json!({}));
        Ok(ctx.service.library_tool(name, args).await.into())
    })
}

fn to_result(r: Result<Value, AutomationError>) -> Result<CallToolResult, McpError> {
    Ok(match r {
        Ok(v) => ok_json(&v),
        Err(e) => fail(e),
    })
}

fn bridge_only(name: &str) -> Result<CallToolResult, McpError> {
    Ok(fail(format!(
        "`{name}` drives the live GUI and needs bridge mode: start the app with \
         `photocraft --control <port> --control-token-file <path>`, then run \
         `local-image-cli mcp --bridge 127.0.0.1:<port> --control-token-file <path>`"
    )))
}

impl PhotocraftMcp {
    pub fn headless() -> Self {
        Self::with_backend(Backend::Headless(Arc::new(Mutex::new(Headless::new()))))
    }

    pub fn headless_with_workspace(workspace: AuthorizedWorkspace) -> Self {
        let mut mcp = Self::with_backend(Backend::Headless(Arc::new(Mutex::new(Headless::with_workspace(workspace.clone())))));
        mcp.library = LibraryCell::new(Some(LibraryFs::Workspace(Arc::new(workspace))));
        mcp
    }

    /// A bridge under the default [`BridgePolicy`]: stored credentials and paid cloud AI stay
    /// out of reach.
    pub fn bridge(addr: &str, token: &str) -> Result<Self, AutomationError> {
        Self::bridge_with_policy(addr, token, BridgePolicy::default())
    }

    pub fn bridge_with_policy(addr: &str, token: &str, policy: BridgePolicy) -> Result<Self, AutomationError> {
        Ok(Self::with_backend(Backend::Bridge(Arc::new(BridgeClient::new(addr, token)?.with_policy(policy)))))
    }

    pub fn with_backend(backend: Backend) -> Self {
        // A headless server's Library starts with no filesystem authority; a bridge has none.
        let policy = match &backend {
            Backend::Headless(_) => Some(LibraryFs::Denied),
            Backend::Bridge(_) => None,
        };
        let mut tool_router = Self::tool_router();
        for def in library_tools::tool_definitions() {
            tool_router.add_route(library_route(&def));
        }
        PhotocraftMcp { backend: Arc::new(backend), library: LibraryCell::new(policy), tool_router }
    }

    /// Serve the `library_*` tools from `library` (for example a session with a library folder
    /// open, or the demo library) instead of a fresh in-memory session.
    pub fn with_library(mut self, library: LibraryHeadless) -> Self {
        let cell = LibraryCell::new(Some(library.policy()));
        cell.allow_destructive.store(self.library.allow_destructive.load(Ordering::Relaxed), Ordering::Relaxed);
        if let Ok(mut slot) = cell.session.lock() {
            *slot = Some(library);
        }
        self.library = cell;
        self
    }

    /// Let the `library_*` tools run Library commands that cannot be undone
    /// (`--allow-destructive`; see [`crate::library::library_command_destructive`]).
    pub fn allow_destructive(self, allow: bool) -> Self {
        self.library.allow_destructive.store(allow, Ordering::Relaxed);
        self
    }

    /// Run a `library_*` tool on the Library session (on a blocking thread).
    async fn library_tool(&self, name: String, args: Value) -> CallToolResult {
        let Some(policy) = self.library.policy.clone() else {
            return fail(LIBRARY_NEEDS_HEADLESS);
        };
        let cell = Arc::clone(&self.library);
        let r = tokio::task::spawn_blocking(move || {
            // Library commands run under the engine's panic guard; a poisoned lock still holds a
            // consistent session, so keep serving.
            let mut slot = cell.session.lock().unwrap_or_else(PoisonError::into_inner);
            let library = slot.get_or_insert_with(|| LibraryHeadless::with_policy(policy));
            library.set_allow_destructive(cell.allow_destructive.load(Ordering::Relaxed));
            library_tools::call_tool(library, &name, &args)
        })
        .await;
        match r {
            Err(e) => fail(format!("task failed: {e}")),
            Ok(Err(e)) => fail(e),
            Ok(Ok(LibraryReply::Json(v))) => ok_json(&v),
            Ok(Ok(LibraryReply::Image { bytes, mime, info })) => image_result(&bytes, mime, info.to_string()),
        }
    }

    /// Serve MCP over stdin/stdout until the client disconnects.
    pub async fn serve_stdio(self) -> Result<(), AutomationError> {
        let running = self.serve(rmcp::transport::stdio()).await.map_err(|e| AutomationError::Other(format!("MCP init: {e}")))?;
        running.waiting().await.map_err(|e| AutomationError::Other(e.to_string()))?;
        Ok(())
    }

    /// Run `f` on the headless session on a blocking thread.
    async fn headless_op<T: Send + 'static>(
        &self,
        f: impl FnOnce(&mut Headless) -> Result<T, AutomationError> + Send + 'static,
    ) -> Option<Result<T, AutomationError>> {
        let Backend::Headless(h) = &*self.backend else {
            return None;
        };
        let h = h.clone();
        Some(
            tokio::task::spawn_blocking(move || {
                // A panicking command poisons the lock, but edits run on a copy
                // of the document (`Session::edit`), so the session is still
                // consistent: keep serving instead of failing every later call.
                let mut g = h.lock().unwrap_or_else(PoisonError::into_inner);
                g.sync_jobs();
                f(&mut g)
            })
            .await
            .unwrap_or_else(|e| Err(AutomationError::Other(format!("task failed: {e}")))),
        )
    }

    fn bridge_client(&self) -> Option<&BridgeClient> {
        match &*self.backend {
            Backend::Bridge(b) => Some(b),
            Backend::Headless(_) => None,
        }
    }

    async fn screenshot(&self, b: &BridgeClient, max_side: Option<u32>) -> Result<CallToolResult, McpError> {
        if max_side.is_some_and(|side| side > MAX_PREVIEW_SIDE) {
            return Ok(fail(format!("automation preview side exceeds {MAX_PREVIEW_SIDE} pixels")));
        }
        let response = match b.call("ui.screenshot", json!({})).await {
            Ok(response) => response,
            Err(error) => return Ok(fail(error)),
        };
        let Some(encoded) = response.get("base64").and_then(Value::as_str) else {
            return Ok(fail("app screenshot response did not contain PNG data"));
        };
        let bytes = match base64::engine::general_purpose::STANDARD.decode(encoded) {
            Ok(bytes) => bytes,
            Err(error) => return Ok(fail(format!("app screenshot data: {error}"))),
        };
        let bytes = match downscale_png(&bytes, max_side.unwrap_or(0)) {
            Ok(Some(small)) => small,
            Ok(None) => bytes,
            Err(error) => return Ok(fail(error)),
        };
        if let Err(error) = check_png(bytes.len()) {
            return Ok(fail(error));
        }
        Ok(png_result(&bytes, "screenshot of the live app window".into()))
    }
}

fn downscale_png(png: &[u8], max_side: u32) -> Result<Option<Vec<u8>>, AutomationError> {
    // A compressed reply's byte limit does not bound its decoded pixel allocation.
    let opts = photocraft_codecs::DecodeOptions {
        limits: photocraft_codecs::Limits { max_width: 8192, max_height: 8192, max_pixels: 16 << 20, max_alloc: 64 << 20 },
        ..Default::default()
    };
    let img = photocraft_codecs::decode_as_with(photocraft_codecs::Format::Png, png, &opts).map_err(|error| AutomationError::Other(error.to_string()))?;
    let (w, h) = img.dimensions();
    if max_side == 0 || w.max(h) <= max_side {
        return Ok(None);
    }
    let s = max_side as f32 / w.max(h) as f32;
    let (nw, nh) = (((w as f32 * s) as u32).max(1), ((h as f32 * s) as u32).max(1));
    let src = img.to_rgba8();
    let mut out = vec![0u8; (nw * nh * 4) as usize];
    for y in 0..nh {
        for x in 0..nw {
            let sx = ((x as f32 + 0.5) / s) as u32;
            let sy = ((y as f32 + 0.5) / s) as u32;
            let si = ((sy.min(h - 1) * w + sx.min(w - 1)) * 4) as usize;
            let di = ((y * nw + x) * 4) as usize;
            out[di..di + 4].copy_from_slice(&src[si..si + 4]);
        }
    }
    let small =
        photocraft_codecs::Image::from_u8(nw, nh, photocraft_codecs::ChannelLayout::Rgba, out).map_err(|error| AutomationError::Other(error.to_string()))?;
    let bytes =
        photocraft_codecs::encode(&small, photocraft_codecs::Format::Png, &Default::default()).map_err(|error| AutomationError::Other(error.to_string()))?;
    Ok(Some(bytes))
}

// Tools

#[tool_router]
impl PhotocraftMcp {
    #[tool(description = "List open documents (index, name, size, dirty) and the active index.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn session_list(&self) -> Result<CallToolResult, McpError> {
        if let Some(r) = self.headless_op(|h| Ok(h.session_list())).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        to_result(b.call("ui.inspect", json!({})).await)
    }

    #[tool(
        description = "Open an image or document file and make it active. Returns index, size and import warnings.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_open(&self, Parameters(p): Parameters<OpenParams>) -> Result<CallToolResult, McpError> {
        let path = PathBuf::from(&p.path);
        if let Some(r) = self.headless_op(move |h| h.open(&path)).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        to_result(b.call("app.open", json!({"path": p.path})).await)
    }

    #[tool(
        description = "Create a new document (defaults: 1920x1080 RGB 8-bit white).",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_new(&self, Parameters(p): Parameters<NewParams>) -> Result<CallToolResult, McpError> {
        let mut params = serde_json::Map::new();
        if let Some(v) = p.width {
            params.insert("width".into(), v.into());
        }
        if let Some(v) = p.height {
            params.insert("height".into(), v.into());
        }
        if let Some(v) = p.mode {
            params.insert("mode".into(), v.into());
        }
        if let Some(v) = p.depth {
            params.insert("depth".into(), v.into());
        }
        if let Some(v) = p.background {
            params.insert("background".into(), v.into());
        }
        if let Some(v) = p.name {
            params.insert("name".into(), v.into());
        }
        self.run_command("file.new".into(), Value::Object(params), true).await
    }

    #[tool(
        description = "Save the document. `.pcraft` is the lossless native format (incremental); other extensions \
        (psd, png, jpg, tif, webp, exr, …) export. Without `path` only a PSD, PSB or .pcraft document is written back to its own         file. Returns warnings about anything the format cannot hold.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_save(&self, Parameters(p): Parameters<SaveParams>) -> Result<CallToolResult, McpError> {
        self.save_impl(p).await
    }

    #[tool(
        description = "Export the document to another format (same as doc_save with an explicit path/format).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_export(&self, Parameters(p): Parameters<SaveParams>) -> Result<CallToolResult, McpError> {
        if p.path.is_none() {
            return Ok(fail("doc_export needs `path`"));
        }
        self.save_impl(p).await
    }

    #[tool(
        description = "Document state as JSON: layer tree (top to bottom), history, selection, active layer.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn doc_inspect(&self, Parameters(p): Parameters<DocIndex>) -> Result<CallToolResult, McpError> {
        if let Some(r) = self.headless_op(move |h| h.inspect(p.index)).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        let params = p.index.map(|index| json!({"document": index})).unwrap_or_else(|| json!({}));
        to_result(b.call("engine.execute", json!({"command": "document.inspect", "params": params})).await)
    }

    #[tool(
        description = "Render the flattened document and return it as a PNG image (bridge mode: window screenshot).",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn doc_render_preview(&self, Parameters(p): Parameters<PreviewParams>) -> Result<CallToolResult, McpError> {
        let max = p.max_side.unwrap_or(1024);
        if let Some(r) = self.headless_op(move |h| h.render_png(p.index, max)).await {
            return Ok(match r {
                Ok(png) => png_result(&png, format!("flattened preview (max side {max})")),
                Err(e) => fail(e),
            });
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        self.screenshot(b, Some(max)).await
    }

    #[tool(
        description = "Make the document at `index` active.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn doc_select(&self, Parameters(p): Parameters<SelectParams>) -> Result<CallToolResult, McpError> {
        match self.headless_op(move |h| h.select(p.index)).await {
            Some(r) => to_result(r),
            None => bridge_only_headless("doc_select"),
        }
    }

    #[tool(
        description = "Close a document (default: the active one) without saving.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = false)
    )]
    async fn doc_close(&self, Parameters(p): Parameters<DocIndex>) -> Result<CallToolResult, McpError> {
        match self.headless_op(move |h| h.close(p.index)).await {
            Some(r) => to_result(r),
            None => bridge_only_headless("doc_close"),
        }
    }

    #[tool(
        description = "List engine commands: id, label, menu path, shortcut, parameter doc, enabled now.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn command_list(&self, Parameters(p): Parameters<ListParams>) -> Result<CallToolResult, McpError> {
        let all = if let Some(r) = self.headless_op(|h| Ok(h.command_list())).await {
            r
        } else {
            let Some(b) = self.bridge_client() else {
                return Ok(no_backend());
            };
            b.call("engine.commands", json!({})).await
        };
        let all = match all {
            Ok(v) => v,
            Err(e) => return Ok(fail(e)),
        };
        let needle = p.filter.map(|f| f.to_lowercase());
        let enabled_only = p.enabled_only.unwrap_or(false);
        let items: Vec<Value> = all
            .as_array()
            .cloned()
            .unwrap_or_else(|| all.get("commands").and_then(Value::as_array).cloned().unwrap_or_default())
            .into_iter()
            .filter(|c| {
                let hay =
                    format!("{} {}", c.get("id").and_then(Value::as_str).unwrap_or(""), c.get("label").and_then(Value::as_str).unwrap_or("")).to_lowercase();
                needle.as_ref().is_none_or(|n| hay.contains(n)) && (!enabled_only || c.get("enabled").and_then(Value::as_bool).unwrap_or(true))
            })
            .collect();
        Ok(ok_json(&Value::Array(items)))
    }

    #[tool(
        description = "Run an engine command by id with JSON params (see command_list). Returns the command's JSON result. \
        Long commands (filters, Content-Aware Fill/Scale, Photomerge, brush import) wait to finish unless `wait` is false: \
        then they run as a background job and the result is {job: id} (see jobs_list, jobs_cancel).",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn command_run(&self, Parameters(p): Parameters<RunParams>) -> Result<CallToolResult, McpError> {
        self.run_command(p.id, p.params.unwrap_or_else(|| json!({})), p.wait.unwrap_or(true)).await
    }

    #[tool(
        description = "List background jobs: running ones with progress (0-1), message and elapsed time, then the last few \
        that ended (state done|failed|cancelled with their result or error). Finished jobs are applied first.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn jobs_list(&self) -> Result<CallToolResult, McpError> {
        self.jobs_call("jobs.list", json!({})).await
    }

    #[tool(
        description = "Cancel a background job by id (or every running job when `job` is omitted). The document is left \
        unchanged.",
        annotations(read_only_hint = false, destructive_hint = false, idempotent_hint = true, open_world_hint = false)
    )]
    async fn jobs_cancel(&self, Parameters(p): Parameters<JobCancelParams>) -> Result<CallToolResult, McpError> {
        self.jobs_call("jobs.cancel", p.job.map_or_else(|| json!({}), |j| json!({"job": j}))).await
    }

    #[tool(
        description = "Run several engine commands in one call (fewer round trips). Returns {completed, failed, \
        results:[{ok, result|error}]}; stops at the first error unless stop_on_error is false.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn command_batch(&self, Parameters(p): Parameters<BatchParams>) -> Result<CallToolResult, McpError> {
        if p.steps.len() > MAX_BATCH_STEPS {
            return Ok(fail(format!("batch contains {} steps; maximum is {MAX_BATCH_STEPS}", p.steps.len())));
        }
        let stop = p.stop_on_error.unwrap_or(true);
        let steps: Vec<Value> =
            p.steps.into_iter().map(|s| json!({"command": s.id, "params": s.params.unwrap_or_else(|| json!({})), "wait": s.wait.unwrap_or(true)})).collect();
        let args = json!({"steps": steps, "stopOnError": stop});
        // The reply travels as escaped JSON text, so steps are charged their escaped size.
        if let Some(r) = self.headless_op(move |h| h.batch_with_budget(&args, BatchReplyBudget::escaped())).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        let mut results = Vec::new();
        let mut failed = 0;
        let mut reply_budget = BatchReplyBudget::escaped();
        for s in &steps {
            let response = b.call("engine.execute", s.clone()).await;
            let was_error = response.is_err();
            let result = match response {
                Ok(value) => json!({"ok": true, "result": value}),
                Err(error) => json!({"ok": false, "error": error.to_string()}),
            };
            if let Err(error) = reply_budget.charge(&result) {
                failed += 1;
                results.push(json!({"ok": false, "error": format!("batch response budget exceeded; current step may have completed: {error}")}));
                break;
            }
            results.push(result);
            if was_error {
                failed += 1;
                if stop {
                    break;
                }
            }
        }
        Ok(ok_json(&json!({"completed": results.len() - failed, "failed": failed, "results": results})))
    }

    // Live-GUI tools (bridge mode)

    #[tool(
        description = "Bridge mode: full UI state of the live app (tool, panels, views, dialogs, windows). For the menu tree, call `control_call` with method `ui.menu.list`.",
        annotations(read_only_hint = true, open_world_hint = false)
    )]
    async fn ui_inspect(&self) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => to_result(b.call("ui.inspect", json!({})).await),
            None => bridge_only("ui_inspect"),
        }
    }

    #[tool(description = "Bridge mode: screenshot of the live app window as PNG.", annotations(read_only_hint = true, open_world_hint = false))]
    async fn ui_screenshot(&self, Parameters(p): Parameters<PreviewParams>) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => self.screenshot(b, p.max_side).await,
            None => bridge_only("ui_screenshot"),
        }
    }

    #[tool(
        description = "Bridge mode: send pointer events (document coordinates) to the active tool; with a Color Picker open they sample the image into it instead.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn ui_pointer(&self, Parameters(p): Parameters<PointerParams>) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => {
                let mut params = json!({"events": p.events});
                if let Some(m) = p.modifiers {
                    params["modifiers"] = m;
                }
                if let Some(button) = p.button {
                    params["button"] = button.into();
                }
                to_result(b.call("ui.pointer", params).await)
            }
            None => bridge_only("ui_pointer"),
        }
    }

    #[tool(
        description = "Bridge mode: activate a menu item by id.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn ui_menu_invoke(&self, Parameters(p): Parameters<MenuParams>) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => to_result(b.call("ui.menu.invoke", json!({"id": p.id})).await),
            None => bridge_only("ui_menu_invoke"),
        }
    }

    #[tool(
        description = "Bridge mode: change UI state (tool, panels, dock, zoom, center, fit, theme, brush settings; see `fields`). Unknown fields are an error.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn ui_set(&self, Parameters(p): Parameters<UiSetParams>) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => to_result(b.call("ui.set", p.fields).await),
            None => bridge_only("ui_set"),
        }
    }

    #[tool(
        description = "Bridge mode: call any control-protocol method (docs/control-protocol.md) with raw params. \
        Requests for stored credentials, and for paid cloud AI unless the server allows it, are refused.",
        annotations(read_only_hint = false, destructive_hint = true, idempotent_hint = false, open_world_hint = true)
    )]
    async fn control_call(&self, Parameters(p): Parameters<ControlParams>) -> Result<CallToolResult, McpError> {
        match self.bridge_client() {
            Some(b) => to_result(b.call(&p.method, p.params.unwrap_or_else(|| json!({}))).await),
            None => bridge_only("control_call"),
        }
    }
}

fn bridge_only_headless(name: &str) -> Result<CallToolResult, McpError> {
    Ok(fail(format!("`{name}` is only available in headless mode (in the GUI use the window/tab UI or control_call)")))
}

impl PhotocraftMcp {
    async fn run_command(&self, id: String, params: Value, wait: bool) -> Result<CallToolResult, McpError> {
        let (id2, params2) = (id.clone(), params.clone());
        if let Some(r) = self.headless_op(move |h| h.command_start(&id2, params2, wait)).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        to_result(b.call("engine.execute", json!({"command": id, "params": params, "wait": wait})).await)
    }

    /// `jobs.list` / `jobs.cancel` in either backend.
    async fn jobs_call(&self, method: &'static str, params: Value) -> Result<CallToolResult, McpError> {
        let p2 = params.clone();
        if let Some(r) = self.headless_op(move |h| h.command_start(method, p2, true)).await {
            return to_result(r);
        }
        let Some(b) = self.bridge_client() else {
            return Ok(no_backend());
        };
        to_result(b.call(method, params).await)
    }

    async fn save_impl(&self, p: SaveParams) -> Result<CallToolResult, McpError> {
        if let Some(q) = p.quality.filter(|q| !(1..=100).contains(q)) {
            return Ok(fail(format!("`quality` must be a whole number from 1 to 100, got {q}")));
        }
        let tiff_compression = match photocraft_engine::file_cmds::tiff_compression_param(&json!({"tiffCompression": p.tiff_compression}), "save") {
            Ok(c) => c,
            Err(e) => return Ok(fail(e.to_string())),
        };
        if let Some(b) = self.bridge_client() {
            let Some(path) = p.path else {
                return Ok(fail("bridge mode needs `path`"));
            };
            // The bridge forwards to the running app's `app.save`, which takes a path only:
            // the other options are headless-only. Saying so beats saving with defaults
            // while the caller believes their quality or format was applied.
            let unsupported: Vec<&str> = [
                p.format.is_some().then_some("format"),
                p.quality.is_some().then_some("quality"),
                p.tiff_layers.then_some("tiffLayers"),
                p.tiff_compression.is_some().then_some("tiffCompression"),
                p.tiff_transparency.is_some().then_some("tiffTransparency"),
                p.tiff_pyramid.then_some("tiffPyramid"),
                p.index.is_some().then_some("index"),
            ]
            .into_iter()
            .flatten()
            .collect();
            if !unsupported.is_empty() {
                return Ok(fail(format!("bridge mode saves with the app's current settings; `{}` need headless mode", unsupported.join("`, `"))));
            }
            return to_result(b.call("app.save", json!({"path": path})).await);
        }
        let Some(r) = self
            .headless_op(move |h| {
                let mut opts = photocraft_io::ExportOptions { tiff_layers: p.tiff_layers, tiff_transparency: p.tiff_transparency, ..Default::default() };
                if let Some(c) = tiff_compression {
                    opts.encode.tiff_compression = c;
                }
                opts.encode.tiff_pyramid = p.tiff_pyramid;
                if let Some(q) = p.quality {
                    opts.encode.jpeg_quality = q;
                    opts.encode.webp_quality = q;
                    opts.encode.webp_lossless = false;
                }
                let path = p.path.map(PathBuf::from);
                h.save(p.index, path.as_deref(), p.format.as_deref(), &opts)
            })
            .await
        else {
            return Ok(no_backend());
        };
        to_result(r)
    }
}

#[tool_handler(router = self.tool_router, name = "local-image", instructions = "Local Image photo editor. Every edit is an engine command: call `command_list` to discover ids and parameter docs, then `command_run` (or `command_batch` for several at once). Use `doc_open`/`doc_new` first, `doc_inspect` for the layer tree, `doc_render_preview` to see the result, and `doc_save` (.pcraft is lossless native; .psd/.png/.jpg/.tif… export). In bridge mode the `ui_*` tools drive the live app (inspect, screenshot, pointer, menus). The Library (photo catalog and raw developer; headless mode) is under the `library_*` tools: library_import → library_query_photos / library_select_photos → library_list_controls → library_set_develop {values: {\"light.exposure\": 0.5}} → library_render_photo to look at the result → library_export; library_command_list / library_command_run reach every Library command. Library positions (crop rects) are normalized 0..1 with the origin at the top-left.")]
impl ServerHandler for PhotocraftMcp {}

/// Used by the render helper in tests and the CLI.
pub fn render_document_png(doc: &photocraft_doc::Document, max_side: u32) -> Result<Vec<u8>, AutomationError> {
    files::render_png(doc, max_side)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_server_introduces_itself_as_local_image() {
        let info = PhotocraftMcp::headless().get_info();
        assert_eq!(info.server_info.name, "local-image");
        let instructions = info.instructions.unwrap();
        assert!(instructions.starts_with("Local Image photo editor."), "{instructions}");
        assert!(!instructions.to_lowercase().contains("photocraft"), "{instructions}");
    }

    #[test]
    fn mcp_text_checks_the_encoded_tool_envelope() {
        // JSON escaping in the outer text-content envelope also consumes the budget.
        let result = ok_json(&json!("\n".repeat(crate::budgets::MAX_RESPONSE_BYTES / 3)));
        assert_eq!(result.is_error, Some(true));
        assert!(json_bytes(&result).is_ok());
        let error = fail("x".repeat(crate::budgets::MAX_RESPONSE_BYTES));
        assert_eq!(error.is_error, Some(true));
        assert!(json_bytes(&error).is_ok());
    }

    #[test]
    fn bridge_screenshot_decode_limits_apply_even_without_downscaling() {
        let image = photocraft_codecs::Image::from_u8(8193, 1, photocraft_codecs::ChannelLayout::Rgba, vec![0; 8193 * 4]).unwrap();
        let png = photocraft_codecs::encode(&image, photocraft_codecs::Format::Png, &Default::default()).unwrap();
        assert!(downscale_png(b"not a png", 32).is_err());
        assert!(downscale_png(&png, 0).is_err());
        assert!(downscale_png(&png, 1024).is_err());
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn a_panicking_command_does_not_wedge_the_session() {
        let mcp = PhotocraftMcp::headless();
        let r = mcp.headless_op(|_| -> Result<(), AutomationError> { panic!("boom") }).await.unwrap();
        assert!(r.is_err());
        let r = mcp.headless_op(|h| h.command_run("file.new", json!({"width": 8, "height": 8}))).await.unwrap();
        assert!(r.is_ok(), "session still usable after a panic: {r:?}");
    }

    /// Regression (#504): the batch budget counted plain JSON, but MCP sends the reply as escaped
    /// text, so a batch the budget stopped could still exceed the tool-result ceiling and the
    /// client lost every step result.
    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_command_batch_stopped_by_the_budget_keeps_its_step_results() {
        let mcp = PhotocraftMcp::headless();
        let step = |id: &str, params: Value| RunParams { id: id.into(), params: Some(params), wait: None };
        let mut steps: Vec<RunParams> = (0..MAX_BATCH_STEPS - 1).map(|_| step("command.list", json!({}))).collect();
        steps.push(step("file.new", json!({"width": 8, "height": 8})));
        let result = mcp.command_batch(Parameters(BatchParams { steps, stop_on_error: Some(false) })).await.unwrap();
        assert_ne!(result.is_error, Some(true), "{:?}", result.content.first().and_then(|c| c.as_text()).map(|t| &t.text[..200.min(t.text.len())]));
        let text = &result.content.first().and_then(|c| c.as_text()).unwrap().text;
        let reply: Value = serde_json::from_str(text).unwrap();
        let results = reply["results"].as_array().unwrap();
        assert!(results.last().unwrap()["error"].as_str().unwrap().contains("batch response budget exceeded"), "{}", results.last().unwrap());
        assert_eq!(reply["completed"].as_u64().unwrap() as usize, results.len() - 1);
        assert_eq!(reply["failed"], 1);
        let docs = mcp.headless_op(|h| Ok(h.session.documents().len())).await.unwrap().unwrap();
        assert_eq!(docs, 0, "the step after the budget ran out did not run");
    }

    /// The Library's tools are served by this one server, over the real protocol, under the
    /// workspace policy; a bridge says where they are instead of failing obscurely.
    #[tokio::test(flavor = "multi_thread")]
    async fn library_tools_over_mcp() {
        use rmcp::model::{CallToolRequestParams, ClientConfig};
        #[derive(Clone, Default)]
        struct Client;
        impl rmcp::ClientHandler for Client {
            fn get_info(&self) -> ClientConfig {
                ClientConfig::default()
            }
        }
        let root = std::env::temp_dir().join(format!("mcp-library-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("in")).unwrap();
        let img = photocraft_codecs::Image::from_u8(40, 30, photocraft_codecs::ChannelLayout::Rgba, vec![120; 40 * 30 * 4]).unwrap();
        let png = photocraft_codecs::encode(&img, photocraft_codecs::Format::Png, &Default::default()).unwrap();
        std::fs::write(root.join("in/p.png"), png).unwrap();
        let server = PhotocraftMcp::headless_with_workspace(AuthorizedWorkspace::new(Some(&root), Some(&root)).unwrap());
        let (s, c) = tokio::io::duplex(1 << 20);
        tokio::spawn(async move {
            if let Ok(running) = server.serve(s).await {
                let _ = running.waiting().await;
            }
        });
        let client = Client.serve(c).await.unwrap();
        let names: Vec<String> = client.list_all_tools().await.unwrap().iter().map(|t| t.name.to_string()).collect();
        for n in ["library_import", "library_set_develop", "library_render_photo", "library_export", "library_command_run", "doc_open", "command_run"] {
            assert!(names.contains(&n.to_string()), "{n}: {names:?}");
        }
        let call = |name: &str, args: Value| {
            let mut p = CallToolRequestParams::new(name.to_owned());
            if let Value::Object(m) = args {
                p = p.with_arguments(m);
            }
            p
        };
        let r = client.call_tool(call("library_import", json!({"paths": ["in"]}))).await.unwrap();
        assert_ne!(r.is_error, Some(true), "{r:?}");
        let r = client.call_tool(call("library_set_develop", json!({"values": {"light.exposure": 0.5}}))).await.unwrap();
        assert_ne!(r.is_error, Some(true), "{r:?}");
        let r = client.call_tool(call("library_render_photo", json!({"size": 4096}))).await.unwrap();
        assert_ne!(r.is_error, Some(true), "{r:?}");
        assert!(r.content.iter().any(|c| c.as_image().is_some_and(|i| i.mime_type == "image/png")));
        let r = client.call_tool(call("library_command_run", json!({"command": "library.browse", "params": {"path": "/"}}))).await.unwrap();
        assert_eq!(r.is_error, Some(true), "ambient-path Library commands stay off");
        client.cancel().await.unwrap();
        let _ = std::fs::remove_dir_all(&root);

        let bridge = PhotocraftMcp::bridge("127.0.0.1:9", &"ab".repeat(32)).unwrap();
        let r = bridge.library_tool("library_query_photos".into(), json!({})).await;
        assert_eq!(r.is_error, Some(true));
        assert!(r.content[0].as_text().unwrap().text.contains("headless Library"));
    }

    /// The MCP server applies finished jobs before every tool call too (#503).
    #[tokio::test(flavor = "multi_thread")]
    async fn mcp_tools_see_a_finished_background_job() {
        let mcp = PhotocraftMcp::headless();
        mcp.headless_op(|h| {
            h.command_run("file.new", json!({"width": 64, "height": 48}))?;
            h.command_run("filter.noise.addNoise", json!({"amount": 50}))?;
            h.command_start("filter.blur.gaussianBlur", json!({"radius": 4}), false)
        })
        .await
        .unwrap()
        .unwrap();
        let t = std::time::Instant::now();
        loop {
            let inspected = mcp.headless_op(|h| h.inspect(None)).await.unwrap().unwrap();
            if inspected["history"].as_array().unwrap().last().unwrap() == "Gaussian Blur" {
                break;
            }
            assert!(t.elapsed().as_secs() < 60, "doc_inspect never saw the finished job: {inspected}");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
}
