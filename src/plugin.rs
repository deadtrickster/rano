//! Plugins: WASM modules that answer hooks — text in, text out. The host discovers what a
//! module answers by enumerating exports, so a new hook is a host-side function, not an ABI
//! change. A module imports exactly what the config granted, under the caps below.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use wasmtime::{Config, Engine, Linker, Module, Store, StoreLimits, StoreLimitsBuilder};

/// Fuel per call: an infinite loop ends in `OutOfFuel`, not a hung editor.
pub const HOOK_FUEL: u64 = 50_000_000;

/// Guest memory per call, refused by the store's limiter.
pub const HOOK_MEMORY: usize = 64 << 20;

/// The largest text handed to a hook, and the largest it may hand back.
pub const MAX_HOOK_BYTES: usize = 16 << 20;

/// A hook call at or over this is slow enough to say so about, once per session per hook.
pub const SLOW_CALL: Duration = Duration::from_millis(50);

/// Slow calls of one hook before the host stands that hook down for the rest of the session.
pub const SLOW_CALLS_BEFORE_DISABLE: u32 = 3;

/// The rate above which the load-time probe calls a hook `SLOW`, in milliseconds per MiB.
pub const SLOW_RATE: f64 = 250.0;

/// The probe's input, and the divisor of its rate. 64 KiB is big enough for a per-MiB figure
/// to mean something and small enough that a hook which only looks slow on a big file is not
/// punished for it.
pub const PROBE_BYTES: usize = 64 << 10;

/// The ABI this host speaks. A module that says anything else is refused rather than guessed at.
pub const ABI: i32 = 1;

/// The sentinel a hook returns to mean "leave the text as it is".
const UNCHANGED: i32 = -1;

/// What the host lets a plugin reach beyond its own text. Nothing is granted by default; the
/// config says `capabilities = ["read-dir"]`, and a module importing anything else is refused
/// at instantiation, by name.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Capabilities {
    /// `rano.read_dir`: a folder's listing, rendered by the host with the built-in dired's
    /// rules. Scoped as `read_file` is: only inside the tree this call is about - the folder of
    /// a file, or a folder itself - resolved first, and a text hook has no path at all. A scope
    /// sitting directly in `/` makes `/` the tree, so such a plugin can list the root.
    pub read_dir: bool,
    /// `rano.read_file`: the bytes of the one file this call is about. Not a filesystem
    /// door: the host answers only for that path, resolved first, and a text hook has no file
    /// to scope to at all.
    pub read_file: bool,
    /// `rano.convert_page`/`rano.convert_page_text`: one page of the file this
    /// call is about, under the host's converters, deadline, caps and scoping.
    pub convert_page: bool,
}

impl Capabilities {
    /// From the config's `capabilities = ["read-dir"]` list: unknown names are ignored (a
    /// misspelt capability is not a grant), and the empty list grants nothing.
    pub fn from_names(names: &[String]) -> Capabilities {
        let has = |name: &str| names.iter().any(|n| n.trim().eq_ignore_ascii_case(name));
        Capabilities {
            read_dir: has("read-dir"),
            read_file: has("read-file"),
            convert_page: has("convert-page"),
        }
    }
}

/// A picture a plugin answered: `width`×`height` RGB, row-major. The ABI
/// payload is `[width u32 LE][height u32 LE][rgb]`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Picture {
    pub width: u32,
    pub height: u32,
    /// `width * height * 3` bytes, never more than [`MAX_HOOK_BYTES`].
    pub rgb: Vec<u8>,
}

impl Picture {
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 3]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let at = (y as usize * self.width as usize + x as usize) * 3;
        Some([self.rgb[at], self.rgb[at + 1], self.rgb[at + 2]])
    }
}

/// One measured hook call. The load probe and the running counter read the same figure, because
/// both are asking the same question: what does this hook cost.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HookCost {
    /// Bytes handed to the hook.
    pub bytes: usize,
    /// Milliseconds the call took, instantiation included - it is paid per call.
    pub ms: u128,
    /// Fuel burnt, of [`HOOK_FUEL`]. The number `Plugin::last_fuel` holds at the call's end.
    pub fuel: u64,
}

impl HookCost {
    /// Milliseconds per MiB: the figure that compares a 64 KiB probe with a 4 MiB save.
    pub fn ms_per_mib(&self) -> f64 {
        let mib = self.bytes.max(1) as f64 / (1 << 20) as f64;
        self.ms as f64 / mib
    }

    /// Over the probe's rate.
    pub fn slow(&self) -> bool {
        self.ms_per_mib() > SLOW_RATE
    }

    /// The three figures, with `SLOW` on the end when the rate earns it.
    pub fn line(&self) -> String {
        let rate = self.ms_per_mib();
        format!(
            "{ms} ms, {rate:.0} ms/MiB, fuel {fuel}{mark}",
            ms = self.ms,
            fuel = self.fuel,
            mark = if self.slow() { " SLOW" } else { "" }
        )
    }
}

/// What the load-time probe found for one hook.
#[derive(Debug, Clone)]
pub struct Probe {
    pub hook: String,
    /// The one call's cost, when the guest ran.
    pub cost: Option<HookCost>,
    /// Why it did not, when it did not.
    pub error: Option<String>,
}

impl Probe {
    pub fn slow(&self) -> bool {
        self.cost.is_some_and(|c| c.slow())
    }

    /// One line for a person: the hook's name and its cost, or why there is none. A hook that
    /// trapped is worth its figures too, so both go.
    pub fn line(&self) -> String {
        match (&self.error, &self.cost) {
            (Some(e), Some(cost)) => format!("{}: {e} ({})", self.hook, cost.line()),
            (Some(e), None) => format!("{}: {e}", self.hook),
            (None, Some(cost)) => format!("{}: {}", self.hook, cost.line()),
            (None, None) => format!("{}: not called", self.hook),
        }
    }
}

/// A loaded plugin: its module, compiled once, and the hooks it answers.
#[derive(Debug)]
pub struct Plugin {
    engine: Engine,
    module: Module,
    path: PathBuf,
    /// The export names that are hooks.
    hooks: Vec<String>,
    /// What the config let it import.
    caps: Capabilities,
    /// Fuel the last call burned; an atomic because `call` takes `&self`.
    fuel: AtomicU64,
    /// A line a call over `slow_call` earned, waiting for the next flash. Said once.
    note: Mutex<Option<String>>,
    /// What a call has to reach to count as slow. [`SLOW_CALL`] unless the host says otherwise.
    slow_call: Duration,
}

impl Plugin {
    /// Load a `.wasm`: compiled and checked here, so a module that would fail
    /// on every save fails at load with one sentence instead.
    pub fn load(path: &Path) -> Result<Plugin, String> {
        Self::load_with(path, Capabilities::default())
    }

    /// [`Self::load`] with granted capabilities; a module importing anything
    /// else is refused here rather than at the first save.
    pub fn load_with(path: &Path, caps: Capabilities) -> Result<Plugin, String> {
        Self::load_hooks(path, caps, &[])
    }

    /// [`Self::load`] with granted capabilities and the host's hook prefixes.
    pub fn load_hooks(
        path: &Path,
        caps: Capabilities,
        prefixes: &[&str],
    ) -> Result<Plugin, String> {
        let bytes = std::fs::read(path).map_err(|e| format!("{}: {e}", path.display()))?;
        Self::from_bytes_hooks(&bytes, path.to_path_buf(), caps, prefixes)
    }

    /// The same, from bytes — the seam the WAT fixtures come through.
    pub fn from_bytes(bytes: &[u8], path: PathBuf) -> Result<Plugin, String> {
        Self::from_bytes_with(bytes, path, Capabilities::default())
    }

    /// [`Self::from_bytes`] under granted capabilities.
    pub fn from_bytes_with(
        bytes: &[u8],
        path: PathBuf,
        caps: Capabilities,
    ) -> Result<Plugin, String> {
        Self::from_bytes_hooks(bytes, path, caps, &[])
    }

    /// [`Self::from_bytes`] with capabilities and the hook prefixes the host recognises:
    /// `on_`/`provider_` always, anything under `prefixes` a text hook. The list is the host's, not
    /// the module's, and an empty prefix is ignored.
    pub fn from_bytes_hooks(
        bytes: &[u8],
        path: PathBuf,
        caps: Capabilities,
        prefixes: &[&str],
    ) -> Result<Plugin, String> {
        let mut config = Config::new();
        // Fuel is what makes a hostile or simply broken loop a bounded cost.
        config.consume_fuel(true);
        let engine = Engine::new(&config).map_err(|e| format!("engine: {e}"))?;
        let module = Module::new(&engine, bytes).map_err(|e| format!("not a wasm module: {e}"))?;
        // The ABI is checked by calling it: a module answering 2 must not run
        // as v1.
        let mut store = Self::store(&engine);
        let instance = Self::linker(&engine, caps, None)
            .instantiate(&mut store, &module)
            .map_err(|e| match Self::refusal(&e) {
                Some(why) => why,
                None => format!("cannot instantiate: {e}"),
            })?;
        let abi = instance
            .get_typed_func::<(), i32>(&mut store, "rano_abi")
            .map_err(|_| "no `rano_abi` export (wanted a function returning 1)".to_string())?;
        let got = abi
            .call(&mut store, ())
            .map_err(|e| format!("`rano_abi` failed: {e}"))?;
        if got != ABI {
            return Err(format!("ABI {got}, this rano speaks {ABI}"));
        }
        // Each hook's SIGNATURE is checked here, so a hook the host could
        // never call is refused at load rather than at the first save.
        let mut hooks: Vec<String> = Vec::new();
        for e in module.exports() {
            let name = e.name().to_string();
            let provider = name.starts_with("provider_");
            let text = name.starts_with("on_")
                || prefixes
                    .iter()
                    .any(|p| !p.is_empty() && name.starts_with(p));
            if !(provider || text) {
                continue;
            }
            if provider {
                if instance
                    .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, &name)
                    .is_err()
                {
                    return Err(format!(
                        "`{name}` has the wrong signature (a provider is (i32, i32, i32, i32) -> i32)"
                    ));
                }
            } else if instance
                .get_typed_func::<(i32, i32), i32>(&mut store, &name)
                .is_err()
            {
                return Err(format!(
                    "`{name}` has the wrong signature (a hook is (i32, i32) -> i32)"
                ));
            }
            hooks.push(name);
        }
        Ok(Plugin {
            engine,
            module,
            path,
            hooks,
            caps,
            fuel: AtomicU64::new(0),
            note: Mutex::new(None),
            slow_call: SLOW_CALL,
        })
    }

    /// Read, compile and probe the file again - a reload's first three steps, before the host
    /// swaps anything. A hook that traps or runs out of fuel here is a refusal, where at load it
    /// was only a sentence, because a reload has a module that was working to keep. A
    /// provider-only plugin has no text hook to probe, so compiling and instantiating it is the
    /// whole gate.
    pub fn reload(&self) -> Result<(Plugin, Vec<Probe>), String> {
        let bytes = std::fs::read(&self.path).map_err(|e| format!("cannot read it: {e}"))?;
        let fresh = Self::from_bytes_with(&bytes, self.path.clone(), self.caps)
            .map_err(|e| format!("it does not compile: {e}"))?;
        let probes = fresh.probe();
        // A hook this session stood down is not a fault in the new module: the stand-down is
        // keyed by path, so it would follow the reload and keep a dead hook dead.
        if let Some(bad) = probes
            .iter()
            .find(|pr| pr.error.is_some() && !fresh.is_disabled(&pr.hook))
        {
            return Err(format!("its probe failed - {}", bad.line()));
        }
        Ok((fresh, probes))
    }

    /// The file it was loaded from (for a message that names the plugin).
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// The hooks it answers, in export order.
    pub fn hooks(&self) -> &[String] {
        &self.hooks
    }

    pub fn has(&self, hook: &str) -> bool {
        self.hooks.iter().any(|h| h == hook)
    }

    /// `on_open`/`on_save`: the text to use, or `None` when the hook left it alone.
    pub fn open(&self, text: &str) -> Result<Option<String>, String> {
        self.call("on_open", text)
    }

    /// `on_save`: the text to write, or `None` when the hook left it alone.
    pub fn save(&self, text: &str) -> Result<Option<String>, String> {
        self.call("on_save", text)
    }

    /// Fuel the last call burned — `HOOK_FUEL` minus what the store had left,
    /// so an out-of-fuel hook reads as the whole budget.
    pub fn last_fuel(&self) -> u64 {
        self.fuel.load(Ordering::Relaxed)
    }

    /// The load-time probe: each hook that receives a file's text, called once on a synthetic
    /// 64 KiB input, with what it cost - the figures an operator wants before a hook is in
    /// their save path, and the reason `last_fuel` was being recorded. It is the host's call,
    /// not the reader's: the figures are printed and the session's counter is left alone.
    ///
    /// What bounds it is fuel. The guest gets the same [`HOOK_FUEL`] a real call gets and it
    /// has no import that can block, so a hook that never finishes ends in `OutOfFuel` here
    /// too: measured, the whole budget burnt on 64 KiB costs 10 ms, per hook.
    ///
    /// A provider is not probed. Its input is a path rather than a text, so a 64 KiB path
    /// measures a call no plugin is ever asked about, and a provider whose `rano_alloc` hands
    /// out room for a path refuses the payload outright instead of running slowly. Providers
    /// are still timed on every real call by the counter below.
    pub fn probe(&self) -> Vec<Probe> {
        let text = probe_text();
        self.hooks
            .iter()
            .filter(|hook| !hook.starts_with("provider_"))
            .map(|hook| {
                if self.is_disabled(hook) {
                    return Probe {
                        hook: hook.clone(),
                        cost: None,
                        error: Some("stood down for this session".to_string()),
                    };
                }
                let (cost, outcome) = self.call_measured(hook, &text, None, false);
                Probe {
                    hook: hook.clone(),
                    cost,
                    error: outcome.err(),
                }
            })
            .collect()
    }

    /// Whether the session has stood this hook down for this file. Its calls answer "leave the
    /// text alone"; the plugin stays loaded and every other hook keeps running.
    pub fn is_disabled(&self, hook: &str) -> bool {
        let table = lock(hook_records_table());
        table
            .get(&(self.path.clone(), hook.to_string()))
            .is_some_and(|r| r.disabled)
    }

    /// How many of this hook's calls the session has counted slow. Keyed by file and hook name,
    /// so it outlives the `Plugin` value that a reload replaces.
    pub fn slow_calls(&self, hook: &str) -> u32 {
        let table = lock(hook_records_table());
        table
            .get(&(self.path.clone(), hook.to_string()))
            .map(|r| r.slow)
            .unwrap_or(0)
    }

    /// What a call has to reach to count as slow: [`SLOW_CALL`] unless the host says otherwise.
    /// The seam a test uses to call every call slow without waiting 50 ms for one.
    pub fn set_slow_call(&mut self, limit: Duration) {
        self.slow_call = limit;
    }

    /// What the host has to say about this plugin that the operator has not heard yet: a first
    /// slow call, a hook stood down. Taken, so each sentence is said once.
    pub fn take_note(&self) -> Option<String> {
        lock(&self.note).take()
    }

    /// Hold a sentence for the next flash, after whatever is already waiting there.
    fn earn(&self, said: Option<String>) {
        let Some(said) = said else { return };
        let mut note = lock(&self.note);
        *note = Some(match note.take() {
            Some(old) => format!("{old}; {said}"),
            None => said,
        });
    }

    /// `provider_open`: what this path should open as, or `None` when the plugin does not
    /// claim it, laid out at the viewport's width.
    pub fn provider_open(
        &self,
        path: &str,
        cols: u32,
        rows: u32,
    ) -> Result<Option<String>, String> {
        self.call_sized("provider_open", path, cols as i32, rows as i32)
    }

    /// `provider_picture`: the picture this path should be drawn as, or `None` when not
    /// claimed; `[width u32 LE][height u32 LE][rgb]` within [`MAX_HOOK_BYTES`], the header
    /// describing exactly the bytes that came. Refused, never clipped.
    pub fn provider_picture(
        &self,
        path: &str,
        cols: u32,
        rows: u32,
    ) -> Result<Option<Picture>, String> {
        let Some(bytes) =
            self.call_bytes("provider_picture", path, Some((cols as i32, rows as i32)))?
        else {
            return Ok(None);
        };
        Self::decode_picture(&bytes)
    }

    fn decode_picture(bytes: &[u8]) -> Result<Option<Picture>, String> {
        if bytes.len() < 8 {
            return Err(format!(
                "`provider_picture` answered {} bytes, too short for the 8-byte header",
                bytes.len()
            ));
        }
        // The length check above is the invariant; `expect` says so if it ever stops holding.
        let width = u32::from_le_bytes(bytes[0..4].try_into().expect("4-byte header"));
        let height = u32::from_le_bytes(bytes[4..8].try_into().expect("4-byte header"));
        if width == 0 || height == 0 {
            return Err(format!(
                "`provider_picture` answered a {width}x{height} picture"
            ));
        }
        let want = u64::from(width) * u64::from(height) * 3;
        if want > MAX_HOOK_BYTES as u64 {
            return Err(format!(
                "`provider_picture` answered a {width}x{height} picture, {} MiB of RGB, above the {} MiB cap",
                want >> 20,
                MAX_HOOK_BYTES >> 20
            ));
        }
        let want = want as usize;
        if bytes.len() != 8 + want {
            return Err(format!(
                "`provider_picture` answered {} bytes for a {width}x{height} picture (wanted {})",
                bytes.len(),
                8 + want
            ));
        }
        Ok(Some(Picture {
            width,
            height,
            rgb: bytes[8..].to_vec(),
        }))
    }

    /// The linker a module is instantiated with: one import per granted capability, and
    /// nothing else. `scope` is the path this call is about, resolved once here, and it is
    /// what [`Capabilities::read_file`] and [`Capabilities::read_dir`] are scoped to.
    fn linker(engine: &Engine, caps: Capabilities, scope: Option<PathBuf>) -> Linker<StoreLimits> {
        // The one file this call is about, resolved once, with the part before a `#` taken:
        // a provider keeps state in a fragment, so `paper.pdf#p=4` is about `paper.pdf`.
        let scoped = scope.and_then(|p| {
            let text = p.to_string_lossy().into_owned();
            let file = text.split('#').next().unwrap_or(&text);
            std::fs::canonicalize(file).ok()
        });
        // The tree `read_dir` may list: the scope itself when the scope is a folder, since the
        // folder viewer is handed the folder it lists, and the folder a file lives in otherwise.
        let tree = scoped.as_ref().map(|p| {
            if p.is_dir() {
                p.clone()
            } else {
                p.parent()
                    .map(Path::to_path_buf)
                    .unwrap_or_else(|| p.clone())
            }
        });
        let mut linker = Linker::new(engine);
        if caps.read_dir {
            // `(path_ptr, path_len, out_ptr, out_cap) -> i32`: bytes written, `-needed`, or
            // `i32::MIN` for an error.
            let f = move |mut caller: wasmtime::Caller<'_, StoreLimits>,
                          a: u32,
                          b: u32,
                          c: u32,
                          d: u32|
                  -> i32 {
                let Some(path) = guest_path(&mut caller, a, b) else {
                    return i32::MIN;
                };
                // Scoped as `read_file` is, to the tree rather than to the one file: both sides
                // are resolved first, so `..` and a link out of the tree land outside it.
                let Some(tree) = tree.as_deref() else {
                    return i32::MIN;
                };
                let Ok(asked) = std::fs::canonicalize(&path) else {
                    return i32::MIN;
                };
                if !asked.starts_with(tree) {
                    return i32::MIN;
                }
                let Ok(rows) = crate::dirview::rows(&asked) else {
                    return i32::MIN;
                };
                let text = format!("{}\n", rows.join("\n"));
                write_guest(&mut caller, c, d, text.as_bytes())
            };
            let _ = linker.func_wrap("rano", "read_dir", f);
        }
        if caps.read_file {
            // The same shape as `read_dir`, but to the file itself rather than to its tree: only
            // the one path this call is about, resolved; anything else is `i32::MIN`.
            let want = scoped.clone();
            let f = move |mut caller: wasmtime::Caller<'_, StoreLimits>,
                          a: u32,
                          b: u32,
                          c: u32,
                          d: u32|
                  -> i32 {
                let Some(path) = guest_path(&mut caller, a, b) else {
                    return i32::MIN;
                };
                let Some(want) = want.as_deref() else {
                    return i32::MIN;
                };
                let Ok(asked) = std::fs::canonicalize(&path) else {
                    return i32::MIN;
                };
                if asked != want {
                    return i32::MIN;
                }
                let Ok(bytes) = std::fs::read(&asked) else {
                    return i32::MIN;
                };
                // Over the cap is a refusal, not a clip: half a file is not the file.
                if bytes.len() > MAX_HOOK_BYTES {
                    return i32::MIN;
                }
                write_guest(&mut caller, c, d, &bytes)
            };
            let _ = linker.func_wrap("rano", "read_file", f);
        }
        if caps.convert_page {
            // One page of the file this call is about, from zero as `pdf::page_rgb` documents.
            // pdf owns the deadline and caps; the path is scoped as `read_file`'s is.
            let want = scoped.clone();
            let f = move |mut caller: wasmtime::Caller<'_, StoreLimits>,
                          page: i32,
                          dpi: i32,
                          out_ptr: u32,
                          out_cap: u32|
                  -> i32 {
                let Some(want) = want.as_deref() else {
                    if std::env::var_os("RANO_PLUGIN_DEBUG").is_some() {
                        eprintln!("rano: convert_page: no file in scope");
                    }
                    return i32::MIN;
                };
                if page < 0 || dpi < 0 {
                    return i32::MIN;
                }
                let (w, h, rgb) = match crate::pdf::page_rgb(want, page as u32, dpi as u32) {
                    Ok(v) => v,
                    Err(e) => {
                        // `i32::MIN` is one answer for several reasons, and a plugin cannot say
                        // which. `RANO_PLUGIN_DEBUG` is where a person finds out.
                        if std::env::var_os("RANO_PLUGIN_DEBUG").is_some() {
                            eprintln!("rano: convert_page({page}, {dpi}) refused: {e}");
                        }
                        return i32::MIN;
                    }
                };
                // The same block `provider_picture` answers with — one picture format, no decoder.
                let mut payload = Vec::with_capacity(8 + rgb.len());
                payload.extend_from_slice(&w.to_le_bytes());
                payload.extend_from_slice(&h.to_le_bytes());
                payload.extend_from_slice(&rgb);
                if payload.len() > MAX_HOOK_BYTES {
                    if std::env::var_os("RANO_PLUGIN_DEBUG").is_some() {
                        eprintln!(
                            "rano: convert_page({page}, {dpi}) is {} MiB, above the {} MiB cap",
                            payload.len() >> 20,
                            MAX_HOOK_BYTES >> 20
                        );
                    }
                    return i32::MIN;
                }
                let wrote = write_guest(&mut caller, out_ptr, out_cap, &payload);
                if std::env::var_os("RANO_PLUGIN_DEBUG").is_some() {
                    eprintln!(
                        "rano: convert_page({page}, {dpi}) -> {w}x{h}, {} bytes, wrote {wrote}, cap {out_cap}",
                        payload.len()
                    );
                }
                if wrote < 0 && std::env::var_os("RANO_PLUGIN_DEBUG").is_some() {
                    eprintln!(
                        "rano: convert_page({page}) needs {} bytes, the plugin offered {out_cap}",
                        payload.len()
                    );
                }
                wrote
            };
            let _ = linker.func_wrap("rano", "convert_page", f);

            // The page's text, for a terminal that cannot draw.
            let want = scoped.clone();
            let f = move |mut caller: wasmtime::Caller<'_, StoreLimits>,
                          page: i32,
                          out_ptr: u32,
                          out_cap: u32|
                  -> i32 {
                let Some(want) = want.as_deref() else {
                    return i32::MIN;
                };
                if page < 0 {
                    return i32::MIN;
                }
                let Ok(text) = crate::pdf::page_text(want, page as u32) else {
                    return i32::MIN;
                };
                if text.len() > MAX_HOOK_BYTES {
                    return i32::MIN;
                }
                write_guest(&mut caller, out_ptr, out_cap, text.as_bytes())
            };
            let _ = linker.func_wrap("rano", "convert_page_text", f);
        }
        linker
    }

    /// Run any text hook: `Ok(None)` when the plugin does not answer it or left the text
    /// alone. One fresh store per call, so nothing a guest allocates accumulates across saves.
    pub fn call(&self, hook: &str, text: &str) -> Result<Option<String>, String> {
        self.call_with(hook, text, None)
    }

    /// [`Self::call`] for a hook that takes the viewport too — a provider.
    fn call_sized(
        &self,
        hook: &str,
        text: &str,
        cols: i32,
        rows: i32,
    ) -> Result<Option<String>, String> {
        self.call_with(hook, text, Some((cols, rows)))
    }

    /// One hook call: two `i32`s for a text hook, four for a provider; the viewport picks which.
    fn call_with(
        &self,
        hook: &str,
        text: &str,
        viewport: Option<(i32, i32)>,
    ) -> Result<Option<String>, String> {
        let Some(bytes) = self.call_bytes(hook, text, viewport)? else {
            return Ok(None);
        };
        let out = std::str::from_utf8(&bytes)
            .map_err(|_| format!("`{hook}` answered bytes that are not text"))?;
        Ok(Some(out.to_string()))
    }

    /// One hook call, in bytes: a text hook and a picture differ only in what
    /// the host makes of the answer.
    fn call_bytes(
        &self,
        hook: &str,
        text: &str,
        viewport: Option<(i32, i32)>,
    ) -> Result<Option<Vec<u8>>, String> {
        self.call_measured(hook, text, viewport, true).1
    }

    /// One hook call and what it cost, the cost travelling with the failure as well as with
    /// the answer. `count` says whether it counts toward this hook's session counter: the load
    /// probe is the host's own call and its figure is already said out loud, so it must not
    /// spend the one sentence a real slow call is owed.
    fn call_measured(
        &self,
        hook: &str,
        text: &str,
        viewport: Option<(i32, i32)>,
        count: bool,
    ) -> (Option<HookCost>, Result<Option<Vec<u8>>, String>) {
        // A call that never ran a guest must not report the previous call's fuel as its own.
        self.fuel.store(0, Ordering::Relaxed);
        if !self.has(hook) {
            return (None, Ok(None));
        }
        // A stood-down hook is never called: the text comes back as the answer, exactly as if
        // the hook had returned the sentinel. Losing a hook costs a transform, never a save.
        if self.is_disabled(hook) {
            return (None, Ok(None));
        }
        if text.len() > MAX_HOOK_BYTES {
            return (
                None,
                Err(format!(
                    "{hook}: {} MiB is above the {} MiB cap",
                    text.len() >> 20,
                    MAX_HOOK_BYTES >> 20
                )),
            );
        }
        let mut cost: Option<HookCost> = None;
        let outcome = (|| -> Result<Option<Vec<u8>>, String> {
            let started = Instant::now();
            // `read_file`'s scope: a provider's input is a path, so that path is
            // the one file this call is about; a text hook has none.
            let scope = viewport.map(|_| PathBuf::from(text));
            let mut store = Self::store(&self.engine);
            let instance = Self::linker(&self.engine, self.caps, scope)
                .instantiate(&mut store, &self.module)
                .map_err(|e| match Self::refusal(&e) {
                    Some(why) => why,
                    None => format!("cannot instantiate: {e}"),
                })?;
            let memory = instance
                .get_memory(&mut store, "memory")
                .ok_or_else(|| "no `memory` export".to_string())?;
            let alloc = instance
                .get_typed_func::<i32, i32>(&mut store, "rano_alloc")
                .map_err(|_| "no `rano_alloc` export (wanted (i32) -> i32)".to_string())?;
            // The input goes where the guest asked; an offset outside its own
            // memory is a broken hook, not a transformed file.
            let at = alloc
                .call(&mut store, text.len() as i32)
                .map_err(|e| format!("`rano_alloc` failed: {e}"))?;
            let at = usize::try_from(at)
                .map_err(|_| "`rano_alloc` answered a negative offset".to_string())?;
            {
                let data = memory.data_mut(&mut store);
                let end = at
                    .checked_add(text.len())
                    .filter(|end| *end <= data.len())
                    .ok_or_else(|| {
                        "`rano_alloc` answered outside the guest's memory".to_string()
                    })?;
                data[at..end].copy_from_slice(text.as_bytes());
            }
            let got = match viewport {
                None => {
                    let f = instance
                        .get_typed_func::<(i32, i32), i32>(&mut store, hook)
                        .map_err(|_| {
                            format!("`{hook}` has the wrong signature (wanted (i32, i32) -> i32)")
                        })?;
                    f.call(&mut store, (at as i32, text.len() as i32))
                }
                Some((cols, rows)) => {
                    let f = instance
                        .get_typed_func::<(i32, i32, i32, i32), i32>(&mut store, hook)
                        .map_err(|_| {
                            format!(
                                "`{hook}` has the wrong signature (wanted (i32, i32, i32, i32) -> i32)"
                            )
                        })?;
                    f.call(&mut store, (at as i32, text.len() as i32, cols, rows))
                }
            };
            // Recorded before the trap becomes a sentence: the gate wants the
            // number either way.
            let left = store.get_fuel().unwrap_or(0);
            let burnt = HOOK_FUEL.saturating_sub(left);
            self.fuel.store(burnt, Ordering::Relaxed);
            let took = started.elapsed();
            cost = Some(HookCost {
                bytes: text.len(),
                ms: took.as_millis(),
                fuel: burnt,
            });
            if count && took >= self.slow_call {
                self.earn(record_slow_call(&self.path, hook, took, self.slow_call));
            }
            let got = got.map_err(|e| format!("trapped: {e}"))?;
            Self::read_answer(&memory, &store, hook, got)
        })();
        (cost, outcome)
    }

    /// The result block a hook answered: two little-endian u32s at the offset it returned, and
    /// the bytes they point at. The sentinel is "leave the text alone".
    fn read_answer(
        memory: &wasmtime::Memory,
        store: &Store<StoreLimits>,
        hook: &str,
        got: i32,
    ) -> Result<Option<Vec<u8>>, String> {
        if got == UNCHANGED {
            return Ok(None);
        }
        let block =
            usize::try_from(got).map_err(|_| format!("`{hook}` answered a negative offset"))?;
        let data = memory.data(store);
        let head = block
            .checked_add(8)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| format!("`{hook}` answered outside the guest's memory"))?;
        // `block + 8` was checked to be inside the memory above.
        let out_ptr =
            u32::from_le_bytes(data[block..block + 4].try_into().expect("4-byte block")) as usize;
        let out_len =
            u32::from_le_bytes(data[block + 4..head].try_into().expect("4-byte block")) as usize;
        if out_len == 0 {
            return Ok(None);
        }
        let end = out_ptr
            .checked_add(out_len)
            .filter(|end| *end <= data.len())
            .ok_or_else(|| format!("`{hook}` answered {out_len} bytes outside its memory"))?;
        if out_len > MAX_HOOK_BYTES {
            return Err(format!(
                "`{hook}` answered {} MiB, above the {} MiB cap",
                out_len >> 20,
                MAX_HOOK_BYTES >> 20
            ));
        }
        Ok(Some(data[out_ptr..end].to_vec()))
    }

    /// A store with the budget this host allows: fuel, and a memory cap the guest's own
    /// `memory.grow` cannot pass.
    fn store(engine: &Engine) -> Store<StoreLimits> {
        let limits = StoreLimitsBuilder::new().memory_size(HOOK_MEMORY).build();
        let mut store = Store::new(engine, limits);
        store.limiter(|s| s);
        // A store without fuel would be unbounded; `consume_fuel(true)` at the engine makes this
        // the one place the budget is set.
        let _ = store.set_fuel(HOOK_FUEL);
        store
    }

    /// Why a module could not be instantiated when the reason is the sandbox, not a mistake.
    fn refusal(e: &wasmtime::Error) -> Option<String> {
        let text = e.to_string();
        if text.contains("unknown import") || text.contains("incompatible import type") {
            Some(format!("imports are not granted to this plugin ({text})"))
        } else if text.contains("out of fuel") {
            Some("out of fuel".to_string())
        } else {
            None
        }
    }

    pub fn summary(&self) -> String {
        if self.hooks.is_empty() {
            format!("{} (no hooks)", self.path.display())
        } else {
            format!("{} ({})", self.path.display(), self.hooks.join(", "))
        }
    }
}

/// What the session has seen of one hook of one file. Keyed by the file and the hook name, so a
/// reload of the same `.wasm` finds the counter it had, and one hook's slowness says nothing
/// about its neighbour's.
#[derive(Debug, Default, Clone, Copy)]
struct HookRecord {
    /// Calls that reached the limit.
    slow: u32,
    /// The slow call has been said about once already.
    flagged: bool,
    /// Stood down for the rest of the session.
    disabled: bool,
}

/// The table is process-wide because `Plugin` is not: a reload throws the value away, and the
/// row that stood a hook down must outlive it.
fn hook_records_table() -> &'static Mutex<HashMap<(PathBuf, String), HookRecord>> {
    static TABLE: LazyLock<Mutex<HashMap<(PathBuf, String), HookRecord>>> =
        LazyLock::new(|| Mutex::new(HashMap::new()));
    &TABLE
}

/// One lock, and a panic somewhere else is no reason to stop measuring.
fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Count a call that reached the limit. The first of a hook is said; the third stands it down;
/// the ones in between are counted in silence, because a flash on every save is noise.
fn record_slow_call(path: &Path, hook: &str, took: Duration, limit: Duration) -> Option<String> {
    let mut table = lock(hook_records_table());
    let r = table
        .entry((path.to_path_buf(), hook.to_string()))
        .or_default();
    r.slow = r.slow.saturating_add(1);
    if r.disabled {
        return None;
    }
    if r.slow >= SLOW_CALLS_BEFORE_DISABLE {
        r.disabled = true;
        return Some(format!(
            "`{hook}` stood down after {} calls over {} ms; saves run without it",
            r.slow,
            limit.as_millis()
        ));
    }
    if r.flagged {
        return None;
    }
    r.flagged = true;
    Some(format!(
        "`{hook}` took {} ms, over {} ms: it is stood down after {SLOW_CALLS_BEFORE_DISABLE} such calls",
        took.as_millis(),
        limit.as_millis()
    ))
}

/// The probe's input: 64 KiB of ordinary text. Lines, so a line-oriented hook does the work a
/// real file of that size would make it do, and nothing a hook could mistake for its own state.
fn probe_text() -> String {
    let line = "rano probe 0001 the quick brown fox jumps over the lazy dog\n";
    let mut text = String::with_capacity(PROBE_BYTES + line.len());
    while text.len() < PROBE_BYTES {
        text.push_str(line);
    }
    // ASCII, so the cut lands on a character boundary.
    text.truncate(PROBE_BYTES);
    text
}

/// The path an import was handed, read out of the guest's own memory.
fn guest_path(
    caller: &mut wasmtime::Caller<'_, StoreLimits>,
    ptr: u32,
    len: u32,
) -> Option<PathBuf> {
    let Some(wasmtime::Extern::Memory(mem)) = caller.get_export("memory") else {
        return None;
    };
    let data = mem.data(&*caller);
    let lo = usize::try_from(ptr).ok()?;
    let len = usize::try_from(len).ok()?;
    let hi = lo.checked_add(len).filter(|end| *end <= data.len())?;
    let text = std::str::from_utf8(&data[lo..hi]).ok()?;
    Some(PathBuf::from(text))
}

/// An import's answer: bytes written, `-needed` for a small buffer, `i32::MIN` for no memory.
fn write_guest(
    caller: &mut wasmtime::Caller<'_, StoreLimits>,
    out_ptr: u32,
    out_cap: u32,
    bytes: &[u8],
) -> i32 {
    let Some(wasmtime::Extern::Memory(mem)) = caller.get_export("memory") else {
        return i32::MIN;
    };
    let out = usize::try_from(out_ptr).unwrap_or(usize::MAX);
    let room = mem.data(&*caller).len();
    if out_cap as usize >= bytes.len() && out.saturating_add(bytes.len()) <= room {
        mem.data_mut(caller)[out..out + bytes.len()].copy_from_slice(bytes);
        return bytes.len() as i32;
    }
    -(bytes.len() as i32)
}

/// A WAT fixture (tests only: no WAT parser rides in the binary).
#[cfg(test)]
fn wat(src: &str) -> Vec<u8> {
    wat::parse_str(src).expect("the fixture is valid wat")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn plugin(src: &str) -> Plugin {
        Plugin::from_bytes(&wat(src), PathBuf::from("fixture.wasm")).expect("loads")
    }

    /// The shape every fixture starts from: memory, ABI, a fixed arena at 1024.
    const BASE: &str = r#"
        (memory (export "memory") 4)
        (func (export "rano_abi") (result i32) i32.const 1)
        (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
    "#;

    #[test]
    fn a_module_without_rano_abi_is_refused() {
        let e = Plugin::from_bytes(
            &wat("(module (memory (export \"memory\") 1))"),
            PathBuf::from("x.wasm"),
        )
        .unwrap_err();
        assert!(e.contains("rano_abi"), "{e}");
    }

    #[test]
    fn a_module_for_another_abi_is_refused_by_number() {
        let e = Plugin::from_bytes(
            &wat(r#"(module
                (memory (export "memory") 1)
                (func (export "rano_abi") (result i32) i32.const 2))"#),
            PathBuf::from("x.wasm"),
        )
        .unwrap_err();
        assert!(e.contains("ABI 2") && e.contains("speaks 1"), "{e}");
    }

    #[test]
    fn a_module_that_imports_anything_is_refused() {
        let e = Plugin::from_bytes(
            &wat(r#"(module
                (import "rano" "read_dir" (func (param i32 i32 i32 i32) (result i32)))
                (memory (export "memory") 1)
                (func (export "rano_abi") (result i32) i32.const 1))"#),
            PathBuf::from("x.wasm"),
        )
        .unwrap_err();
        assert!(e.contains("imports are not granted"), "{e}");
    }

    #[test]
    fn the_sentinel_leaves_the_text_alone() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)"#
        ));
        assert_eq!(p.save("hello").unwrap(), None);
        assert_eq!(p.open("hello").unwrap(), None, "a hook it does not export");
        assert_eq!(
            p.hooks(),
            vec!["on_save".to_string()],
            "discovered by export"
        );
    }

    #[test]
    fn a_result_block_replaces_the_text() {
        // The block points at the input's own bytes, so the save returns its
        // text by the block path rather than the sentinel.
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32)
              (i32.store (i32.const 2048) (i32.const 1024))
              (i32.store (i32.const 2052) (i32.const 5))
              i32.const 2048)"#
        ));
        assert_eq!(p.save("hello").unwrap().as_deref(), Some("hello"));
    }

    #[test]
    fn an_infinite_loop_runs_out_of_fuel() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32)
              (loop $l (br $l)) (i32.const -1))"#
        ));
        let t = std::time::Instant::now();
        let e = p.save("hello").unwrap_err();
        assert!(e.contains("fuel") || e.contains("trapped"), "{e}");
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "bounded");
    }

    #[test]
    fn output_that_is_not_text_is_refused() {
        // The block points at 0xFF bytes: not UTF-8.
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32)
              (i32.store8 (i32.const 1024) (i32.const 255))
              (i32.store (i32.const 2048) (i32.const 1024))
              (i32.store (i32.const 2052) (i32.const 1))
              i32.const 2048)"#
        ));
        let e = p.save("hello").unwrap_err();
        assert!(e.contains("not text"), "{e}");
    }

    #[test]
    fn a_block_pointing_outside_the_memory_is_refused() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32)
              (i32.store (i32.const 2048) (i32.const 999999))
              (i32.store (i32.const 2052) (i32.const 5))
              i32.const 2048)"#
        ));
        let e = p.save("hello").unwrap_err();
        assert!(e.contains("outside"), "{e}");
    }

    #[test]
    fn a_text_above_the_cap_is_refused_before_the_guest_sees_it() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)"#
        ));
        let big = "a".repeat(MAX_HOOK_BYTES + 1);
        let e = p.save(&big).unwrap_err();
        assert!(e.contains("cap"), "{e}");
    }

    #[test]
    fn the_example_module_loads_and_uppercases() {
        let p = Plugin::from_bytes(
            include_bytes!("../examples/plugin-upper/plugin.wasm"),
            PathBuf::from("plugin-upper.wasm"),
        )
        .expect("the example loads");
        assert_eq!(
            p.hooks(),
            vec!["on_open".to_string(), "on_save".to_string()]
        );
        assert_eq!(p.open("hello rano").unwrap().as_deref(), Some("HELLO RANO"));
        assert_eq!(p.save("abc").unwrap().as_deref(), Some("ABC"));
    }

    #[test]
    fn the_dired_example_needs_read_dir_and_then_lists_a_folder() {
        let wasm: &[u8] = include_bytes!("../examples/plugin-dired/plugin.wasm");
        let e = Plugin::from_bytes_with(wasm, PathBuf::from("dired.wasm"), Capabilities::default())
            .unwrap_err();
        assert!(e.contains("imports are not granted"), "{e}");
        // Granted: the folder is claimed, and the answer is the host's listing.
        let p = Plugin::from_bytes_with(
            wasm,
            PathBuf::from("dired.wasm"),
            Capabilities {
                read_dir: true,
                ..Default::default()
            },
        )
        .expect("loads with the grant");
        assert_eq!(p.hooks(), vec!["provider_open".to_string()]);
        let dir = std::env::temp_dir().join(format!("rano_dired_example_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let listing = p
            .provider_open(&dir.to_string_lossy(), 80, 24)
            .expect("no failure")
            .expect("a folder is claimed");
        assert_eq!(
            listing,
            format!("{}\n", crate::dirview::rows(&dir).unwrap().join("\n"))
        );
        // A file is not claimed: `provider_open` answers the sentinel.
        assert_eq!(
            p.provider_open(&dir.join("a.txt").to_string_lossy(), 80, 24)
                .unwrap(),
            None
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_hook_call_is_cheap_once_the_module_is_compiled() {
        let p = Plugin::from_bytes_with(
            include_bytes!("../examples/plugin-upper/plugin.wasm"),
            PathBuf::from("upper.wasm"),
            Capabilities::default(),
        )
        .expect("loads");
        // Warm: one call to register, then a run of them.
        p.save("hello").unwrap();
        let n = 20;
        let t = std::time::Instant::now();
        for _ in 0..n {
            assert_eq!(p.save("hello").unwrap().as_deref(), Some("HELLO"));
        }
        let per = t.elapsed() / n;
        eprintln!("per hook call: {per:?}");
        assert!(
            per < std::time::Duration::from_millis(20),
            "a hook call should be well under a frame: {per:?}"
        );
    }

    #[test]
    fn the_typescript_example_loads_and_uppercases() {
        let p = Plugin::from_bytes(
            include_bytes!("../examples/plugin-upper-as/plugin.wasm"),
            PathBuf::from("upper-as.wasm"),
        )
        .expect("the AssemblyScript example loads");
        assert_eq!(
            p.hooks(),
            vec!["on_open".to_string(), "on_save".to_string()]
        );
        assert_eq!(p.open("hello rano").unwrap().as_deref(), Some("HELLO RANO"));
        assert_eq!(p.save("abc").unwrap().as_deref(), Some("ABC"));
    }

    #[test]
    fn the_typescript_dired_needs_read_dir_and_then_lists_a_folder() {
        let wasm: &[u8] = include_bytes!("../examples/plugin-dired-as/plugin.wasm");
        let e = Plugin::from_bytes_with(
            wasm,
            PathBuf::from("dired-as.wasm"),
            Capabilities::default(),
        )
        .unwrap_err();
        assert!(e.contains("imports are not granted"), "{e}");
        let p = Plugin::from_bytes_with(
            wasm,
            PathBuf::from("dired-as.wasm"),
            Capabilities {
                read_dir: true,
                ..Default::default()
            },
        )
        .expect("loads with the grant");
        assert_eq!(p.hooks(), vec!["provider_open".to_string()]);
        let dir = std::env::temp_dir().join(format!("rano_dired_as_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(dir.join("sub")).unwrap();
        std::fs::write(dir.join("a.txt"), "x").unwrap();
        let listing = p
            .provider_open(&dir.to_string_lossy(), 80, 24)
            .expect("no failure")
            .expect("a folder is claimed");
        assert_eq!(
            listing,
            format!("{}\n", crate::dirview::rows(&dir).unwrap().join("\n"))
        );
        assert_eq!(
            p.provider_open(&dir.join("a.txt").to_string_lossy(), 80, 24)
                .unwrap(),
            None,
            "a file is not claimed"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A folder for one test, named for it and for this process, emptied first.
    fn scratch(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rano_plugin_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A module that asks `rano.read_dir` for `path` - a fixed string in its data, so the ask
    /// is not the call's own path - and answers `Y` when the host listed it, `N` when it
    /// refused. `provider` picks the hook arity: four parameters, or a text hook's two.
    fn read_dir_asker(hook: &str, provider: bool, path: &str) -> Plugin {
        let ask = path.replace('\\', "\\\\").replace('"', "\\\"");
        let params = if provider {
            "i32 i32 i32 i32"
        } else {
            "i32 i32"
        };
        let src = format!(
            r#"
            (module
              (import "rano" "read_dir" (func $read_dir (param i32 i32 i32 i32) (result i32)))
              (memory (export "memory") 4)
              (data (i32.const 4096) "{ask}")
              (func (export "rano_abi") (result i32) i32.const 1)
              (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
              (func (export "{hook}") (param {params}) (result i32)
                (i32.store8 (i32.const 2048)
                  (if (result i32)
                    (i32.ge_s
                      (call $read_dir
                        (i32.const 4096) (i32.const {len})
                        (i32.const 6144) (i32.const 65536))
                      (i32.const 0))
                    (then (i32.const 89))
                    (else (i32.const 78))))
                (i32.store (i32.const 3072) (i32.const 2048))
                (i32.store (i32.const 3076) (i32.const 1))
                i32.const 3072))"#,
            len = ask.len()
        );
        Plugin::from_bytes_with(
            &wat(&src),
            PathBuf::from("asker.wasm"),
            Capabilities {
                read_dir: true,
                ..Default::default()
            },
        )
        .expect("loads with the grant")
    }

    /// The answer of one provider call about `scope`.
    fn asked_from(p: &Plugin, scope: &Path) -> Option<String> {
        p.provider_open(&scope.to_string_lossy(), 80, 24)
            .expect("no failure")
    }

    #[test]
    fn a_plugin_cannot_list_a_folder_outside_the_opened_file_tree() {
        let root = scratch("read_dir_outside");
        std::fs::create_dir_all(root.join("inside")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("inside").join("a.txt"), "x").unwrap();
        std::fs::write(root.join("outside").join("secret"), "x").unwrap();
        let scope = root.join("inside").join("a.txt");
        // A folder beside the tree, and the tree's own parent: neither is the tree.
        for asked in [root.join("outside"), root.clone()] {
            let p = read_dir_asker("provider_open", true, &asked.to_string_lossy());
            assert_eq!(
                asked_from(&p, &scope).as_deref(),
                Some("N"),
                "{} was listed from a call about {}",
                asked.display(),
                scope.display()
            );
        }
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn the_opened_files_folder_and_below_are_still_listed() {
        let root = scratch("read_dir_inside");
        let folder = root.join("inside");
        std::fs::create_dir_all(folder.join("deep")).unwrap();
        std::fs::write(folder.join("a.txt").clone(), "x").unwrap();
        let scope = folder.join("a.txt");
        for asked in [folder.clone(), folder.join("deep")] {
            let p = read_dir_asker("provider_open", true, &asked.to_string_lossy());
            assert_eq!(
                asked_from(&p, &scope).as_deref(),
                Some("Y"),
                "{} was refused although it is the opened file's tree",
                asked.display()
            );
        }
        // The folder viewer is handed the folder itself, so a folder is its own tree.
        let p = read_dir_asker("provider_open", true, &folder.to_string_lossy());
        assert_eq!(asked_from(&p, &folder).as_deref(), Some("Y"));
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_dot_dot_escape_from_the_opened_file_tree_is_refused() {
        let root = scratch("read_dir_dotdot");
        std::fs::create_dir_all(root.join("inside")).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(root.join("inside").join("a.txt"), "x").unwrap();
        std::fs::write(root.join("outside").join("secret"), "x").unwrap();
        let scope = root.join("inside").join("a.txt");
        let asked = root.join("inside").join("..").join("outside");
        let p = read_dir_asker("provider_open", true, &asked.to_string_lossy());
        assert_eq!(
            asked_from(&p, &scope).as_deref(),
            Some("N"),
            "{asked:?} walked out of the tree"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_link_out_of_the_opened_file_tree_is_refused() {
        let root = scratch("read_dir_link");
        let inside = root.join("inside");
        std::fs::create_dir_all(&inside).unwrap();
        std::fs::create_dir_all(root.join("outside")).unwrap();
        std::fs::write(inside.join("a.txt"), "x").unwrap();
        std::fs::write(root.join("outside").join("secret"), "x").unwrap();
        // The link's own name is inside the tree; where it points is not.
        std::os::unix::fs::symlink(root.join("outside"), inside.join("link")).unwrap();
        let scope = inside.join("a.txt");
        let asked = inside.join("link");
        let p = read_dir_asker("provider_open", true, &asked.to_string_lossy());
        assert_eq!(
            asked_from(&p, &scope).as_deref(),
            Some("N"),
            "{asked:?} followed a link out of the tree"
        );
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_call_about_no_file_lists_nothing() {
        let folder = scratch("read_dir_noscope");
        std::fs::write(folder.join("a.txt"), "x").unwrap();
        // A text hook has no path in scope, and `read_dir` is still an import it may hold.
        let p = read_dir_asker("on_save", false, &folder.to_string_lossy());
        assert_eq!(
            p.save("hello").unwrap().as_deref(),
            Some("N"),
            "a hook with no file in scope listed a folder"
        );
        let _ = std::fs::remove_dir_all(&folder);
    }

    #[test]
    fn capabilities_are_named_not_guessed() {
        let names = vec!["read-dir".to_string()];
        assert!(Capabilities::from_names(&names).read_dir);
        assert!(Capabilities::from_names(&["READ-DIR".to_string()]).read_dir);
        assert!(!Capabilities::from_names(&["read_file".to_string()]).read_dir);
        assert!(!Capabilities::from_names(&[]).read_dir);
    }

    #[test]
    fn the_summary_names_the_file_and_the_hooks() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_open") (param i32 i32) (result i32) i32.const -1)
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)"#
        ));
        let s = p.summary();
        assert!(
            s.contains("fixture.wasm") && s.contains("on_open") && s.contains("on_save"),
            "{s}"
        );
    }

    const PANE: &str = r#"
        (memory (export "memory") 4)
        (func (export "rano_abi") (result i32) i32.const 1)
        (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
        (data (i32.const 4096) "pane:x")
        (func (export "pane_x") (param i32 i32) (result i32)
          (i32.store (i32.const 8192) (i32.const 4096))
          (i32.store (i32.const 8196) (i32.const 6))
          i32.const 8192)
    "#;

    #[test]
    fn a_prefixed_export_is_a_hook_only_when_the_host_names_the_prefix() {
        let p = plugin(PANE);
        assert!(p.hooks().is_empty(), "{:?}", p.hooks());
        assert_eq!(p.call("pane_x", "hello").unwrap(), None);

        let p = Plugin::from_bytes_hooks(
            &wat(PANE),
            PathBuf::from("pane.wasm"),
            Capabilities::default(),
            &["pane_"],
        )
        .expect("loads");
        assert_eq!(p.hooks(), vec!["pane_x".to_string()]);
        assert_eq!(
            p.call("pane_x", "hello").unwrap().as_deref(),
            Some("pane:x")
        );
    }

    #[test]
    fn prefixes_are_added_beside_on_and_provider() {
        let src = format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)
            (func (export "provider_open") (param i32 i32 i32 i32) (result i32) i32.const -1)"#
        );
        let p = Plugin::from_bytes_hooks(
            &wat(&src),
            PathBuf::from("x.wasm"),
            Capabilities::default(),
            &["pane_"],
        )
        .expect("loads");
        assert_eq!(
            p.hooks(),
            vec!["on_save".to_string(), "provider_open".to_string()]
        );
    }

    #[test]
    fn a_prefixed_export_with_the_wrong_signature_is_refused_naming_it() {
        let src = r#"(module
            (memory (export "memory") 1)
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "pane_x") (param i32) (result i32) i32.const 0))"#;
        let e = Plugin::from_bytes_hooks(
            &wat(src),
            PathBuf::from("pane.wasm"),
            Capabilities::default(),
            &["pane_"],
        )
        .unwrap_err();
        assert!(e.contains("pane_x") && e.contains("signature"), "{e}");
        Plugin::from_bytes_hooks(
            &wat(src),
            PathBuf::from("pane.wasm"),
            Capabilities::default(),
            &[],
        )
        .expect("loads when nothing claims pane_");
    }

    #[test]
    fn load_hooks_sees_the_prefixed_hooks_of_a_file() {
        let path = std::env::temp_dir().join(format!("rano_pane_{}.wasm", std::process::id()));
        std::fs::write(&path, wat(PANE)).unwrap();
        let p = Plugin::load_hooks(&path, Capabilities::default(), &["pane_"]).expect("loads");
        assert_eq!(p.hooks(), vec!["pane_x".to_string()]);
        assert_eq!(
            p.call("pane_x", "hello").unwrap().as_deref(),
            Some("pane:x")
        );
        let _ = std::fs::remove_file(&path);
    }

    #[test]
    fn last_fuel_is_what_the_last_call_burned() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)"#
        ));
        assert_eq!(p.last_fuel(), 0, "no call has run yet");
        p.save("hello").unwrap();
        let burnt = p.last_fuel();
        assert!(burnt > 0 && burnt <= HOOK_FUEL, "{burnt}");
        p.call("on_open", "hello").unwrap();
        assert_eq!(p.last_fuel(), 0, "a hook it does not export is not a call");
    }

    const READ_FILE: &str = r#"
        (import "rano" "read_file" (func $read_file (param i32 i32 i32 i32) (result i32)))
        (memory (export "memory") 4)
        (func (export "rano_abi") (result i32) i32.const 1)
        (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
        (data (i32.const 6000) "ok")
        (data (i32.const 6010) "no")
    "#;

    fn read_file_caps() -> Capabilities {
        Capabilities {
            read_file: true,
            ..Default::default()
        }
    }

    fn temp_dir(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("rano_{tag}_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    fn self_reader() -> Plugin {
        let src = format!(
            r#"{READ_FILE}
            (func (export "provider_open") (param $p i32) (param $l i32) (param i32) (param i32) (result i32)
              (local $got i32)
              (local.set $got
                (call $read_file (local.get $p) (local.get $l) (i32.const 7000) (i32.const 2048)))
              (if (i32.le_s (local.get $got) (i32.const 0))
                (then
                  (i32.store (i32.const 8000) (i32.const 6010))
                  (i32.store (i32.const 8004) (i32.const 2)))
                (else
                  (i32.store (i32.const 8000) (i32.const 7000))
                  (i32.store (i32.const 8004) (local.get $got))))
              (i32.const 8000))"#
        );
        Plugin::from_bytes_with(
            &wat(&src),
            PathBuf::from("read-file.wasm"),
            read_file_caps(),
        )
        .expect("loads with the grant")
    }

    fn other_reader(path: &str) -> Plugin {
        let src = format!(
            r#"{READ_FILE}
            (data (i32.const 4096) "{path}")
            (func (export "provider_open") (param i32 i32 i32 i32) (result i32)
              (local $got i32)
              (local.set $got
                (call $read_file (i32.const 4096) (i32.const {len}) (i32.const 7000) (i32.const 2048)))
              (if (i32.le_s (local.get $got) (i32.const 0))
                (then
                  (i32.store (i32.const 8000) (i32.const 6010))
                  (i32.store (i32.const 8004) (i32.const 2)))
                (else
                  (i32.store (i32.const 8000) (i32.const 6000))
                  (i32.store (i32.const 8004) (i32.const 2))))
              (i32.const 8000))"#,
            len = path.len()
        );
        Plugin::from_bytes_with(
            &wat(&src),
            PathBuf::from("read-file.wasm"),
            read_file_caps(),
        )
        .expect("loads with the grant")
    }

    #[test]
    fn read_file_is_refused_without_the_grant() {
        let src = format!("(module {READ_FILE})");
        let e = Plugin::from_bytes(&wat(&src), PathBuf::from("read-file.wasm")).unwrap_err();
        assert!(
            e.contains("imports are not granted") && e.contains("read_file"),
            "{e}"
        );
    }

    #[test]
    fn read_file_answers_only_for_the_file_the_call_was_about() {
        let dir = temp_dir("read_file_scope");
        let a = dir.join("a.txt");
        let b = dir.join("b.txt");
        std::fs::write(&a, "A\n").unwrap();
        std::fs::write(&b, "B\n").unwrap();
        let a_text = a.to_string_lossy().to_string();

        // The file the call is about: answered, byte for byte.
        let p = self_reader();
        assert_eq!(
            p.provider_open(&a_text, 80, 24).unwrap().as_deref(),
            Some("A\n")
        );

        // A sibling in the same folder: refused.
        let p = other_reader(&b.to_string_lossy());
        assert_eq!(
            p.provider_open(&a_text, 80, 24).unwrap().as_deref(),
            Some("no"),
            "a granted read_file must not read a path the call is not about"
        );

        // A file outside the reader's world entirely: the same refusal.
        let p = other_reader("/etc/shadow");
        assert_eq!(
            p.provider_open(&a_text, 80, 24).unwrap().as_deref(),
            Some("no"),
            "read-file is not a filesystem capability"
        );

        // Another spelling of the same file resolves to it, and is answered.
        let dots = format!(
            "{}/../{}/a.txt",
            dir.display(),
            dir.file_name().unwrap().to_string_lossy()
        );
        let p = other_reader(&dots);
        assert_eq!(
            p.provider_open(&a_text, 80, 24).unwrap().as_deref(),
            Some("ok"),
            "`..` and `.` spell the same file"
        );

        // A text hook is asked about a text, not a path, so it has no file to scope to.
        let src = format!(
            r#"{READ_FILE}
            (data (i32.const 4096) "{a_text}")
            (func (export "on_open") (param i32 i32) (result i32)
              (local $got i32)
              (local.set $got
                (call $read_file (i32.const 4096) (i32.const {len}) (i32.const 7000) (i32.const 2048)))
              (if (i32.le_s (local.get $got) (i32.const 0))
                (then
                  (i32.store (i32.const 8000) (i32.const 6010))
                  (i32.store (i32.const 8004) (i32.const 2)))
                (else
                  (i32.store (i32.const 8000) (i32.const 6000))
                  (i32.store (i32.const 8004) (i32.const 2))))
              (i32.const 8000))"#,
            len = a_text.len()
        );
        let p = Plugin::from_bytes_with(
            &wat(&src),
            PathBuf::from("read-file.wasm"),
            read_file_caps(),
        )
        .expect("loads with the grant");
        assert_eq!(
            p.call("on_open", "some text").unwrap().as_deref(),
            Some("no"),
            "a text hook has no file to read"
        );

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn read_file_will_not_answer_a_file_above_the_cap() {
        let dir = temp_dir("read_file_cap");
        let big = dir.join("big.bin");
        std::fs::write(&big, vec![b'x'; MAX_HOOK_BYTES + 1]).unwrap();
        let p = self_reader();
        assert_eq!(
            p.provider_open(&big.to_string_lossy(), 80, 24)
                .unwrap()
                .as_deref(),
            Some("no")
        );
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn stl_fixture(name: &str) -> PathBuf {
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("examples/plugin-stl/fixtures")
            .join(name)
    }

    fn stl_plugin() -> Plugin {
        Plugin::from_bytes_with(
            include_bytes!("../examples/plugin-stl/plugin.wasm"),
            PathBuf::from("plugin-stl.wasm"),
            read_file_caps(),
        )
        .expect("the STL example loads with read-file")
    }

    #[test]
    fn the_stl_example_needs_read_file_and_then_renders() {
        let wasm: &[u8] = include_bytes!("../examples/plugin-stl/plugin.wasm");
        let e = Plugin::from_bytes_with(wasm, PathBuf::from("stl.wasm"), Capabilities::default())
            .unwrap_err();
        assert!(
            e.contains("imports are not granted") && e.contains("read_file"),
            "{e}"
        );

        let p = stl_plugin();
        assert_eq!(
            p.hooks(),
            vec!["provider_open".to_string(), "provider_picture".to_string()]
        );

        // Not an STL: not mine.
        let txt = stl_fixture("cube.stl").with_extension("txt");
        assert_eq!(
            p.provider_picture(&txt.to_string_lossy(), 80, 24).unwrap(),
            None
        );
        assert_eq!(
            p.provider_open(&txt.to_string_lossy(), 80, 24).unwrap(),
            None
        );

        // An STL: a well-formed header, two pixels per cell, and a cube actually drawn.
        let ascii = stl_fixture("cube.stl");
        let picture = p
            .provider_picture(&ascii.to_string_lossy(), 80, 24)
            .unwrap()
            .expect("a cube is claimed");
        assert_eq!(
            (picture.width, picture.height),
            (80, 48),
            "2 pixels per cell"
        );
        assert_eq!(picture.rgb.len(), 80 * 48 * 3);
        let corner = picture.pixel(0, 0).unwrap();
        let lit = (0..48u32)
            .flat_map(|y| (0..80u32).map(move |x| (x, y)))
            .filter(|&(x, y)| picture.pixel(x, y).unwrap() != corner)
            .count();
        assert!(lit > 100, "the cube should be drawn: {lit} pixels lit");
        eprintln!("provider_picture fuel: {}", p.last_fuel());

        // The binary flavour of the same cube: the same picture, so both readers agree.
        let binary = p
            .provider_picture(&stl_fixture("cube-binary.stl").to_string_lossy(), 80, 24)
            .unwrap()
            .expect("claimed");
        assert_eq!(binary, picture, "binary and ASCII parse to one cube");

        // A viewport no plugin could fill is refused by the plugin itself, not clipped.
        assert_eq!(
            p.provider_picture(&ascii.to_string_lossy(), 4000, 4000)
                .unwrap(),
            None,
            "a viewport above the plugin's own cap is not mine"
        );

        // The fallback: one character per cell, for a terminal with no graphics protocol.
        let text = p
            .provider_open(&ascii.to_string_lossy(), 40, 12)
            .unwrap()
            .expect("claimed");
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines.len(), 12, "{text}");
        assert!(
            lines.iter().all(|l| l.chars().count() == 40),
            "a line per row of 40 cells: {text}"
        );
        assert!(
            text.chars().any(|c| c != ' ' && c != '\n'),
            "the ramp should draw something: {text}"
        );
        eprintln!("provider_open fuel: {}", p.last_fuel());
    }

    fn picture_answer(width: u32, height: u32, out_len: u32) -> Plugin {
        plugin(&format!(
            r#"{BASE}
            (func (export "provider_picture") (param i32 i32 i32 i32) (result i32)
              (i32.store (i32.const 4096) (i32.const {width}))
              (i32.store (i32.const 4100) (i32.const {height}))
              (i32.store (i32.const 8192) (i32.const 4096))
              (i32.store (i32.const 8196) (i32.const {out_len}))
              i32.const 8192)"#
        ))
    }

    #[test]
    fn an_oversized_picture_is_refused_rather_than_clipped() {
        let p = picture_answer(4096, 4096, 12);
        let e = p.provider_picture("/tmp/model.stl", 80, 24).unwrap_err();
        assert!(e.contains("cap") && e.contains("4096x4096"), "{e}");
    }

    #[test]
    fn a_picture_header_that_disagrees_with_its_bytes_is_refused() {
        let p = picture_answer(2, 2, 12);
        let e = p.provider_picture("/tmp/model.stl", 80, 24).unwrap_err();
        assert!(e.contains("wanted 20"), "{e}");
        // The same header with its bytes is a picture; an eight-byte header and 2x2 RGB.
        let p = picture_answer(2, 2, 20);
        let pic = p
            .provider_picture("/tmp/model.stl", 80, 24)
            .unwrap()
            .expect("claimed");
        assert_eq!((pic.width, pic.height, pic.rgb.len()), (2, 2, 12));
    }

    #[test]
    fn a_picture_shorter_than_its_header_is_refused() {
        let p = picture_answer(2, 2, 4);
        let e = p.provider_picture("/tmp/model.stl", 80, 24).unwrap_err();
        assert!(e.contains("too short"), "{e}");
    }

    #[test]
    fn a_picture_with_no_pixels_is_refused() {
        let p = picture_answer(0, 4, 12);
        let e = p.provider_picture("/tmp/model.stl", 80, 24).unwrap_err();
        assert!(e.contains("0x4"), "{e}");
    }

    #[test]
    fn the_stl_examples_rgb_buffer_is_three_bytes_a_pixel() {
        let src = include_str!("../examples/plugin-stl/src/main.zig");
        assert!(
            src.contains("rgb: [3 * max_pixels]u8"),
            "the picture buffer must be three bytes a pixel; `max_pixels` bytes is a third of \
             the picture and the rest is written past it"
        );
    }

    #[test]
    fn a_plugin_with_no_picture_hook_claims_nothing() {
        let p = Plugin::from_bytes(
            include_bytes!("../examples/plugin-upper/plugin.wasm"),
            PathBuf::from("upper.wasm"),
        )
        .expect("loads");
        assert_eq!(p.provider_picture("/tmp/model.stl", 80, 24).unwrap(), None);
    }

    #[test]
    fn a_picture_that_never_finishes_runs_out_of_fuel() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "provider_picture") (param i32 i32 i32 i32) (result i32)
              (loop $l (br $l)) (i32.const -1))"#
        ));
        let t = std::time::Instant::now();
        let e = p.provider_picture("/tmp/model.stl", 80, 24).unwrap_err();
        assert!(e.contains("fuel") || e.contains("trapped"), "{e}");
        assert!(t.elapsed() < std::time::Duration::from_secs(5), "bounded");
        assert_eq!(p.last_fuel(), HOOK_FUEL, "the whole budget was burnt");
    }

    #[test]
    fn a_picture_hook_cannot_grow_past_the_memory_cap() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "provider_picture") (param i32 i32 i32 i32) (result i32)
              (if (i32.eq (memory.grow (i32.const 2000)) (i32.const -1))
                (then
                  (i32.store (i32.const 4096) (i32.const 1))
                  (i32.store (i32.const 4100) (i32.const 1))
                  (i32.store (i32.const 8192) (i32.const 4096))
                  (i32.store (i32.const 8196) (i32.const 11)))
                (else))
              (i32.const 8192))"#
        ));
        let pic = p
            .provider_picture("/tmp/model.stl", 80, 24)
            .unwrap()
            .expect("the limiter refused the growth, so the 1x1 picture is the answer");
        assert_eq!((pic.width, pic.height), (1, 1));
    }

    /// A plugin at a path only one test uses: the slow-call counter is keyed by path, so two
    /// tests that both trip `fixture.wasm` would read each other's count.
    fn plugin_at(name: &str, src: &str) -> Plugin {
        Plugin::from_bytes(&wat(src), PathBuf::from(format!("{name}.wasm"))).expect("loads")
    }

    const ONE_HOOK: &str = r#"
        (func (export "on_save") (param i32 i32) (result i32) i32.const -1)"#;

    #[test]
    fn the_probe_input_is_64_kib_of_ordinary_text() {
        let text = probe_text();
        assert_eq!(text.len(), PROBE_BYTES);
        assert!(
            text.lines().count() > 1000,
            "a line-oriented hook has work to do"
        );
    }

    #[test]
    fn the_probe_calls_every_text_hook_once_on_64_kib() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_open") (param i32 i32) (result i32) i32.const -1)
            (func (export "on_save") (param i32 i32) (result i32) i32.const -1)
            (func (export "provider_open") (param i32 i32 i32 i32) (result i32) i32.const -1)"#
        ));
        let probes = p.probe();
        let names: Vec<&str> = probes.iter().map(|x| x.hook.as_str()).collect();
        assert_eq!(
            names,
            vec!["on_open", "on_save"],
            "one report per text hook, and the provider is not asked"
        );
        for probe in probes {
            assert_eq!(probe.error, None, "{}: {:?}", probe.hook, probe.error);
            let cost = probe.cost.expect("the hook ran");
            assert_eq!(
                cost.bytes, PROBE_BYTES,
                "{} was not probed on 64 KiB",
                probe.hook
            );
            assert!(cost.fuel > 0 && cost.fuel <= HOOK_FUEL, "{}", cost.fuel);
        }
    }

    /// A provider takes a path, not a text: `examples/plugin-stl` hands out room for a path
    /// from a 4 KiB arena and refuses anything larger, so probing one on 64 KiB would report a
    /// refusal where there is no slowness to report.
    #[test]
    fn a_provider_is_not_probed() {
        let p = stl_plugin();
        assert_eq!(
            p.hooks(),
            vec!["provider_open".to_string(), "provider_picture".to_string()],
            "it does answer hooks"
        );
        assert_eq!(p.probe().len(), 0, "providers answer a path, not a text");
    }

    #[test]
    fn a_probe_reports_a_hook_that_never_finishes_and_the_fuel_it_burnt() {
        let p = plugin(&format!(
            r#"{BASE}
            (func (export "on_save") (param i32 i32) (result i32) (loop $l (br $l)) (i32.const -1))"#
        ));
        let probes = p.probe();
        let e = probes[0].error.as_deref().unwrap_or_default();
        assert!(e.contains("fuel") || e.contains("trapped"), "{e}");
        // The fuel is the number that says why: the whole budget went on a 64 KiB input.
        assert_eq!(probes[0].cost.map(|c| c.fuel), Some(HOOK_FUEL));
        assert!(
            probes[0].line().starts_with("on_save: trapped"),
            "{}",
            probes[0].line()
        );
    }

    #[test]
    fn the_probe_marks_a_slow_rate_and_only_the_rate() {
        let at = |ms: u128| HookCost {
            bytes: PROBE_BYTES,
            ms,
            fuel: 0,
        };
        // 64 KiB is a sixty-fourth of a MiB, so 16 ms there is 256 ms/MiB, and 15 is 240.
        assert_eq!(at(16).ms_per_mib(), 256.0);
        assert_eq!(at(15).ms_per_mib(), 240.0);
        assert!(at(16).slow(), "{} is over the rate", at(16).line());
        assert!(!at(15).slow(), "{} is under it", at(15).line());
        // The line says the three figures, and `SLOW` when the rate earns it.
        let slow = at(16).line();
        assert!(
            slow.contains("16 ms") && slow.contains("ms/MiB") && slow.contains("fuel"),
            "{slow}"
        );
        assert!(slow.ends_with("SLOW"), "{slow}");
        assert!(!at(15).line().contains("SLOW"), "{}", at(15).line());
    }

    #[test]
    fn the_probe_does_not_spend_the_session_counter() {
        let mut p = plugin_at("probe-no-count", &format!("{BASE}{ONE_HOOK}"));
        // Every call this plugin makes is slow, and the probe makes one before any real one.
        p.set_slow_call(Duration::ZERO);
        let probes = p.probe();
        assert_eq!(probes[0].cost.map(|c| c.bytes), Some(PROBE_BYTES));
        assert_eq!(
            p.slow_calls("on_save"),
            0,
            "the host's call is not the reader's"
        );
        assert!(p.take_note().is_none(), "and the probe says nothing");
        p.save("hello").unwrap();
        assert_eq!(p.slow_calls("on_save"), 1, "the first real call counts");
    }

    /// The probe is not an event the plugin can see: every call gets a fresh instantiation, so
    /// nothing the probe did survives into the reader's call. The hook's own counter says one
    /// call, not the three it was actually asked for.
    #[test]
    fn a_plugin_cannot_see_that_it_was_probed() {
        let p = plugin(
            r#"(module
            (memory (export "memory") 4)
            (global $seen (mut i32) (i32.const 0))
            (func (export "rano_abi") (result i32) i32.const 1)
            (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
            (data (i32.const 4096) "123456789")
            (func (export "on_open") (param i32 i32) (result i32)
              (global.set $seen (i32.add (global.get $seen) (i32.const 1)))
              (i32.store (i32.const 2048) (i32.add (i32.const 4095) (global.get $seen)))
              (i32.store (i32.const 2052) (i32.const 1))
              i32.const 2048))"#,
        );
        assert_eq!(p.probe().len(), 1);
        assert_eq!(p.probe().len(), 1);
        assert_eq!(
            p.open("x").unwrap().as_deref(),
            Some("1"),
            "the hook starts from zero"
        );
    }

    #[test]
    fn a_slow_call_is_said_once_and_the_third_stands_the_hook_down() {
        let mut p = plugin_at("slow-flag", &format!("{BASE}{ONE_HOOK}"));
        p.set_slow_call(Duration::ZERO);
        assert_eq!(p.slow_calls("on_save"), 0, "nothing has been called yet");
        p.save("a").unwrap();
        let said = p.take_note().expect("the first slow call is said");
        assert!(
            said.contains("on_save") && said.contains("stood down after 3"),
            "{said}"
        );
        p.save("a").unwrap();
        assert!(p.take_note().is_none(), "the second is silence");
        assert_eq!(p.slow_calls("on_save"), 2);
        p.save("a").unwrap();
        let said = p.take_note().expect("the third is the stand-down");
        assert!(
            said.contains("stood down") && said.contains("saves run without it"),
            "{said}"
        );
        assert!(p.is_disabled("on_save"));
        p.save("a").unwrap();
        assert!(
            p.take_note().is_none(),
            "a stood-down hook has nothing more to say"
        );
        assert_eq!(
            p.slow_calls("on_save"),
            3,
            "and it is not called again to count"
        );
    }

    #[test]
    fn standing_one_hook_down_leaves_its_neighbours_running() {
        let mut p = plugin_at(
            "slow-one-hook",
            &format!(
                r#"{BASE}
                (data (i32.const 4096) "opened")
                (func (export "on_open") (param i32 i32) (result i32)
                  (i32.store (i32.const 2048) (i32.const 4096))
                  (i32.store (i32.const 2052) (i32.const 6))
                  i32.const 2048)
                {ONE_HOOK}"#
            ),
        );
        p.set_slow_call(Duration::ZERO);
        for _ in 0..3 {
            p.save("x").unwrap();
        }
        assert!(p.is_disabled("on_save"), "the slow one is stood down");
        assert!(!p.is_disabled("on_open"), "its neighbour is not");
        assert_eq!(p.open("x").unwrap().as_deref(), Some("opened"));
        assert_eq!(
            p.save("x").unwrap(),
            None,
            "a stood-down hook leaves the text alone"
        );
    }

    #[test]
    fn the_counter_survives_a_reload() {
        let mut p = plugin_at("slow-reload", &format!("{BASE}{ONE_HOOK}"));
        p.set_slow_call(Duration::ZERO);
        p.save("x").unwrap();
        assert_eq!(p.slow_calls("on_save"), 1);
        // A reload replaces the `Plugin` value; the count must not go with it.
        let mut again = plugin_at("slow-reload", &format!("{BASE}{ONE_HOOK}"));
        assert_eq!(
            again.slow_calls("on_save"),
            1,
            "the count outlived the value"
        );
        again.set_slow_call(Duration::ZERO);
        again.save("x").unwrap();
        assert!(
            !again.is_disabled("on_save"),
            "two of three is not a stand-down"
        );
        again.save("x").unwrap();
        assert!(
            again.is_disabled("on_save"),
            "the third call after the reload stands it down, not the third from scratch"
        );
        // A different file is a different hook: one plugin's slow save says nothing about
        // another's.
        let other = plugin_at("slow-reload-other", &format!("{BASE}{ONE_HOOK}"));
        assert_eq!(other.slow_calls("on_save"), 0);
        assert!(!other.is_disabled("on_save"));
    }
}

#[cfg(test)]
mod convert_page_tests {
    use super::*;

    fn importer(import: &str, params: &str) -> Vec<u8> {
        wat::parse_str(format!(
            r#"(module
                 (import "rano" "{import}" (func (param {params}) (result i32)))
                 (memory (export "memory") 1)
                 (func (export "rano_abi") (result i32) i32.const 1)
                 (func (export "rano_alloc") (param i32) (result i32) i32.const 1024)
               )"#
        ))
        .expect("a module")
        .to_vec()
    }

    #[test]
    fn the_grant_is_required_to_import_it() {
        let wasm = importer("convert_page", "i32 i32 i32 i32");
        assert!(
            Plugin::from_bytes_hooks(
                &wasm,
                PathBuf::from("t.wasm"),
                Capabilities::default(),
                &["provider_open"],
            )
            .is_err(),
            "an ungranted import must be refused"
        );
        assert!(
            Plugin::from_bytes_hooks(
                &wasm,
                PathBuf::from("t.wasm"),
                Capabilities {
                    convert_page: true,
                    ..Capabilities::default()
                },
                &["provider_open"],
            )
            .is_ok(),
            "the grant is what admits it"
        );
    }

    #[test]
    fn the_capability_is_named_convert_page() {
        for name in ["convert-page", "CONVERT-PAGE"] {
            let caps = Capabilities::from_names(&[name.to_string()]);
            assert!(caps.convert_page, "{name}");
            assert!(!caps.read_file, "{name} is not read-file");
        }
    }
}
