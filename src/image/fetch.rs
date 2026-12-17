//! A picture the document names by URL: whose call it is to fetch, the request that asks for
//! it, and where the bytes are kept.
//!
//! The policy: **a GitHub host or a path in the document's own folder is fetched without
//! asking; any other host is asked about once, and the answer is remembered for that host.**
//! The question is one prompt, the answer one line in `$XDG_STATE_HOME/rano/image-hosts`, and
//! `deny` is an answer like `allow` — a host refused once is never fetched again, which is what
//! makes the prompt a decision rather than a nuisance. Nothing is written into the document's
//! tree: the bytes go to `$XDG_CACHE_HOME/rano/images`, keyed by a digest of the URL.
//!
//! Three rules hold the boundary, and each has the test that says so:
//!
//! - **https only**, the same pair the self-update uses — [`crate::update::require_https`] in
//!   code and `--proto =https` in the flags — and `-q` first, so `~/.curlrc` is never read.
//! - **no redirect is followed.** `--proto-redir` pins the scheme and nothing else, so an
//!   allowlisted host can hand the request to a host nobody approved. `--max-redirs 0` refuses
//!   that at the point of contact: by the time `%{url_effective}` can be read, the bytes have
//!   already come from the other host and the reader's address has already been shown to it.
//!   curl still exits 0 on a refused redirect (measured: `code=302`, empty body, exit 0), so
//!   the status in the write-out is the check, and the effective host is the second one.
//! - **8 MiB and 10 s.** `--max-filesize` stops the transfer; the size is checked again after
//!   it, because `--max-filesize` only knows what the server chose to advertise.
//!
//! Nothing here waits. [`Fetcher::request`] queues and returns; [`Fetcher::poll`] collects on
//! the editor's next tick, which is what lets a preview draw a picture a fraction of a second
//! late rather than hold the frame open for the whole round trip.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, TryRecvError};
use std::time::Duration;

/// The hosts fetched without asking. Matched whole and case-insensitively, never as a
/// suffix: `raw.githubusercontent.com.evil.test` is the whole trick and a suffix match hands
/// it to the first character of it.
pub const ALLOWED_HOSTS: &[&str] = &[
    "github.com",
    "raw.githubusercontent.com",
    "user-images.githubusercontent.com",
    "avatars.githubusercontent.com",
    "gist.githubusercontent.com",
    "objects.githubusercontent.com",
    // Git LFS media: a repository that stores its pictures in LFS serves every one of them
    // from here, so a github README's screenshots arrive on this host and nowhere else.
    "media.githubusercontent.com",
];

/// The most one fetched picture may be. Half the 16 MiB the disk reader allows a file it is
/// already holding: a thing arriving over a socket is asked for less.
pub const MAX_BYTES: u64 = 8 * 1024 * 1024;

/// One request's whole budget. [`crate::update::Curl::get_bytes`] allows 120 s for a release
/// binary and that is the right budget for one; a preview picture is worth a tenth of it.
pub const FETCH_TIMEOUT: Duration = Duration::from_secs(10);

/// How many pictures may be arriving at once. A document with a dozen remote references is
/// a dozen requests, and a dozen sockets is a dozen ways to be slow together.
pub const MAX_IN_FLIGHT: usize = 3;

/// What curl is told to write where stdout can carry it: the status it answered with, and
/// the address it ended on. Both are policy, and neither is in the body.
pub const WRITE_OUT: &str = "%{http_code} %{url_effective}";

/// What a reference is to the fetch layer. The distinction that matters is the first one:
/// a path is the disk reader's business and a URL is this module's.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Target {
    /// No `://`: a path, resolved against the document's folder by [`super::resolve`].
    Local,
    /// `https://` to one of [`ALLOWED_HOSTS`]. `url` is what to ask for, which is not always
    /// what the document said — see [`canonical`].
    Allowed { url: String, host: String },
    /// `https://` to a host nobody named: one question, then the answer is remembered.
    Other { url: String, host: String },
    /// Not fetchable, with the sentence for the reader. A URL is never tried as a path
    /// instead: `http://x/y.png` opening a file called that would be a surprise twice over.
    Rejected(String),
}

/// Which of the three a target is. The `://` test is the one `markdown::images` used to make
/// the whole decision; here it only decides whom to ask.
pub fn classify(target: &str) -> Target {
    if !target.contains("://") {
        return Target::Local;
    }
    // One https rule for the whole program, the self-update's: a scheme this refuses is
    // refused by the fetcher too, so saying it here is the same sentence, earlier.
    if let Err(e) = crate::update::require_https(target) {
        return Target::Rejected(e);
    }
    // The decision is on the address the request ends up at, not the one the document wrote:
    // a `github.com/…/raw/…` link is served by `raw.githubusercontent.com`, and the host the
    // reader approves — or is never asked about — is the one the bytes come from.
    let url = canonical(target);
    let host = match host_of(&url) {
        Ok(h) => h,
        Err(e) => return Target::Rejected(e),
    };
    if ALLOWED_HOSTS.iter().any(|a| *a == host) {
        Target::Allowed { url, host }
    } else {
        Target::Other { url, host }
    }
}

/// The authority an `https://` URL writes: everything between the scheme and the path, query
/// or fragment. A backslash is refused rather than read: curl takes `\` as part of the userinfo,
/// so `https://raw.githubusercontent.com\@example.com/` is host `raw.githubusercontent.com` to a
/// parser that stops at the backslash and `example.com` to curl. Two grammars are not reconciled
/// by reading harder, and this is the one place the authority is split.
fn raw_authority(url: &str) -> Result<&str, String> {
    let rest = url
        .strip_prefix("https://")
        .ok_or_else(|| format!("{url}: only https is fetched"))?;
    let end = rest.find(['/', '?', '#']).unwrap_or(rest.len());
    let auth = &rest[..end];
    if auth.contains('\\') {
        return Err(format!(
            "{url}: a backslash in the host is not read (curl would call it userinfo)"
        ));
    }
    Ok(auth)
}

/// The host an `https://` URL asks, as the policy sees it: lowercase, no userinfo, no port
/// but 443, no trailing root dot. Every one of those is a shape in which the host the reader
/// typed is not the host the request goes to.
pub fn host_of(url: &str) -> Result<String, String> {
    let auth = raw_authority(url)?;
    if auth.is_empty() {
        return Err(format!("{url}: no host to ask"));
    }
    // `user@host`: the host is what follows the LAST `@`, so `https://github.com@evil.test/`
    // is read as what it is — a request to evil.test wearing github's name.
    let authority = match auth.rfind('@') {
        Some(at) => &auth[at + 1..],
        None => auth,
    };
    let (host, port) = match authority.strip_prefix('[') {
        // A bracketed literal: the port is after the bracket, not after a colon inside it.
        Some(bracketed) => {
            let end = bracketed
                .find(']')
                .ok_or_else(|| format!("{url}: an IPv6 literal without its bracket"))?;
            let after = &bracketed[end + 1..];
            (&bracketed[..end], after.strip_prefix(':'))
        }
        None => match authority.find(':') {
            Some(colon) => (&authority[..colon], Some(&authority[colon + 1..])),
            None => (authority, None),
        },
    };
    if let Some(p) = port {
        // `--proto =https` does not stop `https://169.254.169.254:8443/`, and a port other
        // than 443 on a host named in a document is a different service, not the same one.
        if p != "443" {
            return Err(format!("{url}: port {p} is not fetched (443 only)"));
        }
    }
    let host = host.trim_end_matches('.').to_ascii_lowercase();
    if host.is_empty() {
        return Err(format!("{url}: no host to ask"));
    }
    if host.chars().any(|c| c.is_whitespace() || (c as u32) < 0x20) {
        return Err(format!("{url}: that is not a host"));
    }
    // An address is not a host a reader can approve. The answer file records names, so an
    // allowance for `169.254.169.254` would be a standing permission to read whatever that
    // address serves, and a preview is rendered from a document somebody else wrote: the
    // metadata endpoint of the machine rano is running on is exactly the thing a picture
    // reference can name. No picture CDN is an address.
    if is_address(&host) {
        return Err(format!(
            "{url}: an address is not fetched, only a named host"
        ));
    }
    Ok(host)
}

/// A dotted quad (leading zeros and all — `0251.0254.169.254` is the same endpoint to the
/// resolver) or an IPv6 literal: an address rather than a name.
fn is_address(host: &str) -> bool {
    if host.contains(':') {
        return true;
    }
    let mut parts = host.split('.');
    parts.clone().count() == 4
        && parts.all(|p| !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()))
}

/// The address to ask, for the two `github.com` shapes a person pastes. `github.com` answers
/// both with a 302 rather than the bytes, and redirects are not followed here, so the link
/// is rewritten to the host that answers directly. This is a function of the URL and nothing
/// a server said — which is the whole point of taking the redirect away.
pub fn canonical(url: &str) -> String {
    let Some(rest) = url.strip_prefix("https://github.com/") else {
        return url.to_string();
    };
    // `<owner>/<repo>/{raw|blob}/<ref-and-path>`; a ref may itself hold `/`, and the raw
    // host's layout has the same shape, so everything past the mode carries across.
    let parts: Vec<&str> = rest.splitn(4, '/').collect();
    if parts.len() != 4 {
        return url.to_string();
    }
    let (owner, repo, mode, tail) = (parts[0], parts[1], parts[2], parts[3]);
    if owner.is_empty() || repo.is_empty() || tail.is_empty() {
        return url.to_string();
    }
    if !matches!(mode.to_ascii_lowercase().as_str(), "raw" | "blob") {
        return url.to_string();
    }
    format!("https://raw.githubusercontent.com/{owner}/{repo}/{tail}")
}

/// The curl line for one picture, built apart from the process so a test can read the exact
/// request without running it. `-q` first comes from [`crate::update::curl_args`], which is
/// the one place those flags are written; `-L` is NOT in what that returns with `false`.
pub fn fetch_args(url: &str, out: &Path) -> Vec<String> {
    let mut args = crate::update::curl_args(false);
    args.extend([
        "--max-redirs".to_string(),
        "0".to_string(),
        "--max-time".to_string(),
        FETCH_TIMEOUT.as_secs().to_string(),
        "--max-filesize".to_string(),
        MAX_BYTES.to_string(),
        // curl globs `{}` and `[]` into a fan-out of transfers and writes one `-w` line per
        // transfer; `check_written` reads the first status while `-o` holds the last body, so a
        // glob in a URL is a picture from the right host that nobody asked for. `-g` turns it off.
        "-g".to_string(),
        "-o".to_string(),
        out.display().to_string(),
        "-w".to_string(),
        WRITE_OUT.to_string(),
        url.to_string(),
    ]);
    args
}

/// What curl's non-zero exit means, in the reader's words. 63 is `CURLE_FILESIZE`: the
/// server said the body was past `--max-filesize`, which is a decision and not a failure.
pub fn curl_error(code: Option<i32>) -> String {
    match code {
        Some(63) => format!("over the {} MiB cap", MAX_BYTES / (1024 * 1024)),
        Some(c) => format!("curl exited {c}"),
        None => "curl was killed".to_string(),
    }
}

/// What curl answered: the status and the address it ended on. A redirect is not followed, so
/// a 3xx means the document's address holds nothing, and an address that is not the one asked
/// means the request left the policy — either way the body is not drawn.
///
/// The effective address is compared by HOST and not as a string: curl normalises an empty
/// path (`https://x.test` becomes `https://x.test/`), and a same-host answer is not a
/// redirect out of the allowlist.
pub fn check_written(url: &str, written: &str) -> Result<(), String> {
    let (code, effective) = written.trim().split_once(' ').ok_or_else(|| {
        format!("curl answered {written:?}, which says nothing about the picture")
    })?;
    let code: u16 = code
        .parse()
        .map_err(|_| format!("curl answered {written:?}, which is not a status"))?;
    if !(200..300).contains(&code) {
        // Only a 3xx is a redirect, and a 404 told in redirect's words sends the reader to
        // fix a link that was never the problem.
        return Err(if (300..400).contains(&code) {
            format!("HTTP {code}: no picture there (a redirect is not followed)")
        } else {
            format!("HTTP {code}: no picture there")
        });
    }
    match (host_of(effective), host_of(url)) {
        (Ok(got), Ok(asked)) if got == asked => Ok(()),
        (Ok(got), Ok(asked)) => Err(format!(
            "asked {asked}, the request ended at {got}: a redirect is not followed"
        )),
        // An address curl invented that this module cannot parse is not an address to trust.
        _ => Err(format!("curl ended at {effective}, which is not a host")),
    }
}

/// Where a fetched picture lives: the reader's cache, never the document's folder. A picture
/// belongs to the person who fetched it, not to the repository that named it — a preview that
/// dropped bytes into a working tree would leave the reader's `git status` dirty with files
/// they never asked for.
pub fn cache_dir() -> PathBuf {
    base_dir("XDG_CACHE_HOME", ".cache")
        .join("rano")
        .join("images")
}

/// [`cache_dir`] under a base the caller names, so a test builds its own and never writes
/// into anyone's real cache.
pub fn cache_dir_under(base: &Path) -> PathBuf {
    base.join("rano").join("images")
}

/// Where the reader's per-host answers are kept: the state dir, not the config file. A prompt
/// answer is a thing that happened, not a line of configuration, and writing it into
/// `config.toml` would rewrite a hand-kept file with a parser that does not keep comments.
pub fn host_file() -> PathBuf {
    base_dir("XDG_STATE_HOME", ".local/state")
        .join("rano")
        .join("image-hosts")
}

fn base_dir(env: &str, fallback: &str) -> PathBuf {
    match std::env::var_os(env) {
        // The XDG spec says a relative base dir is ignored, and a relative one would put the
        // cache or the answer file under whatever the process's cwd happens to be.
        Some(v) if !v.is_empty() && Path::new(&v).is_absolute() => PathBuf::from(v),
        _ => std::env::var_os("HOME")
            .map(|h| PathBuf::from(h).join(fallback))
            .unwrap_or_else(|| PathBuf::from(fallback)),
    }
}

/// The cache file for one URL: a digest, and nothing of the URL's own shape. The URL is
/// somebody else's text, and `../`, a NUL, a 500-character path or a newline are all things a
/// filename must not be built out of. The digest is also what makes two different URLs two
/// different files, which a sanitised basename would not: `a/x.png` and `b/x.png` are one
/// name, and drawing the wrong picture is exactly the failure nobody sees.
pub fn cache_path(dir: &Path, url: &str) -> PathBuf {
    use sha2::Digest;
    let mut hasher = sha2::Sha256::new();
    hasher.update(url.as_bytes());
    let hex: String = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    dir.join(format!("{}{}", hex, extension_of(url)))
}

/// The extension to keep, so a `.jpg` arriving over a socket still reaches the converter that
/// can read a `.jpg`. Alphanumerics only, five at most, and `img` when there is nothing to
/// keep — the same rule as the digest, applied to the one part of the name worth having.
fn extension_of(url: &str) -> String {
    let path = url
        .strip_prefix("https://")
        .unwrap_or(url)
        .split(['?', '#'])
        .next()
        .unwrap_or("");
    let last = path.rsplit('/').next().unwrap_or("");
    let ext: String = last
        .rsplit_once('.')
        .map(|(_, e)| e)
        .unwrap_or("")
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .flat_map(|c| c.to_lowercase())
        .take(5)
        .collect();
    if ext.is_empty() {
        return ".img".to_string();
    }
    format!(".{ext}")
}

/// The reader's answers, one line per host. `deny` is kept like `allow`: the point of asking
/// once is that a refusal ends the question.
#[derive(Debug)]
pub struct Hosts {
    path: PathBuf,
    answers: HashMap<String, bool>,
}

impl Hosts {
    /// The answers in `path`; a file that is not there is no answers, and a line this cannot
    /// read is skipped rather than an error — a hand-kept file is allowed to hold a comment.
    pub fn at(path: &Path) -> Hosts {
        let text = std::fs::read_to_string(path).unwrap_or_default();
        Hosts {
            path: path.to_path_buf(),
            answers: parse_hosts(&text),
        }
    }

    pub fn default_path() -> PathBuf {
        host_file()
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn answer(&self, host: &str) -> Option<bool> {
        self.answers.get(&host.to_ascii_lowercase()).copied()
    }

    /// Remember one answer. An existing line for that host is rewritten where it stands and
    /// everything else in the file — a comment, a note, a host added by hand — is kept.
    pub fn set(&mut self, host: &str, yes: bool) -> Result<(), String> {
        let host = host.to_ascii_lowercase();
        self.answers.insert(host.clone(), yes);
        let word = if yes { "allow" } else { "deny" };
        let line = format!("{word} {host}");
        let mut text = std::fs::read_to_string(&self.path).unwrap_or_default();
        // A hand-kept file may be CRLF and `lines()`/`join("\n")` would rewrite every line of
        // it: the terminator the file already uses is the one put back.
        let eol = if text.contains("\r\n") { "\r" } else { "" };
        let mut replaced = false;
        if !text.is_empty() {
            let kept: Vec<String> = text
                .split('\n')
                .map(|l| {
                    let bare = l.strip_suffix('\r').unwrap_or(l);
                    if host_line(bare).map(|(h, _)| h == host).unwrap_or(false) {
                        replaced = true;
                        format!("{line}{eol}")
                    } else {
                        l.to_string()
                    }
                })
                .collect();
            text = kept.join("\n");
            if !text.ends_with('\n') {
                text.push_str(eol);
                text.push('\n');
            }
        }
        if !replaced {
            if text.is_empty() {
                text.push_str("# rano: which hosts a markdown preview may fetch pictures from.\n");
                text.push_str(
                    "# One `allow <host>` or `deny <host>` per line; `deny` ends the question.\n",
                );
            }
            text.push_str(&line);
            text.push_str(eol);
            text.push('\n');
        }
        if let Some(parent) = self.path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        crate::atomic_write::write_atomic(&self.path, text.as_bytes())
            .map_err(|e| format!("{}: {e}", self.path.display()))
    }
}

/// One line of the answer file. A comment is a comment; anything that is not `allow` or
/// `deny` followed by one word is not an answer.
fn host_line(line: &str) -> Option<(String, bool)> {
    let line = line.trim();
    if line.is_empty() || line.starts_with('#') {
        return None;
    }
    let (word, host) = line.split_once(char::is_whitespace)?;
    let host = host.trim();
    if host.is_empty() || host.contains(char::is_whitespace) {
        return None;
    }
    match word.to_ascii_lowercase().as_str() {
        "allow" => Some((host.to_ascii_lowercase(), true)),
        "deny" => Some((host.to_ascii_lowercase(), false)),
        _ => None,
    }
}

fn parse_hosts(text: &str) -> HashMap<String, bool> {
    let mut out = HashMap::new();
    for line in text.lines() {
        if let Some((host, yes)) = host_line(line) {
            out.insert(host, yes);
        }
    }
    out
}

/// How a picture is pulled. A trait so the policy, the cache and the poll are all testable
/// with no network and no curl; the machine's answer is [`Curl`].
pub trait Fetch: Send + Sync {
    /// Write the body of `url` into `out`, or say why not. Blocking by nature: this runs on a
    /// fetch thread and never on the frame's. The cache directory exists by the time it is
    /// called; whether what arrived is a picture, and whether it is small enough, is decided
    /// by [`Fetcher::poll`] rather than here, so that one rule holds for any implementor.
    fn fetch(&self, url: &str, out: &Path) -> Result<(), String>;
}

/// The machine's answer: `curl`, as a subprocess rather than a TLS stack, with the arguments
/// [`fetch_args`] builds.
pub struct Curl;

/// Whether an address is one the policy will not fetch from. A host on the allowlist is a
/// name, not an address: a name that points at loopback, the local network or the cloud
/// metadata endpoint is still a name on that list, and the fetch would leave the machine.
pub fn address_refused(ip: std::net::IpAddr) -> Option<&'static str> {
    match ip {
        std::net::IpAddr::V4(v4) => {
            if v4.is_loopback() {
                Some("loopback")
            } else if v4.is_private() {
                Some("a private address")
            } else if v4.is_link_local() {
                Some("link-local")
            } else if v4.is_unspecified() || v4.is_broadcast() {
                Some("not a host")
            } else {
                None
            }
        }
        std::net::IpAddr::V6(v6) => {
            // `::ffff:a.b.c.d` is an IPv4 address in a v6 coat: its first segment is 0 and it is
            // neither loopback nor fc00::/fe80:: by the v6 tests, so it is read as the v4
            // address it maps to rather than falling through to None.
            if let Some(v4) = v6.to_ipv4_mapped() {
                return address_refused(std::net::IpAddr::V4(v4));
            }
            let seg = v6.segments();
            if v6.is_loopback() {
                Some("loopback")
            } else if v6.is_unspecified() {
                Some("not a host")
            } else if seg[0] & 0xfe00 == 0xfc00 {
                Some("a private address")
            } else if seg[0] & 0xffc0 == 0xfe80 {
                Some("link-local")
            } else {
                None
            }
        }
    }
}

/// The address `host` resolves to, refused if any answer it gives is one the policy will not
/// fetch: a name that answers both a public and a loopback address is a name to leave alone.
fn checked_address(host: &str) -> Result<std::net::IpAddr, String> {
    use std::net::ToSocketAddrs;
    let all: Vec<std::net::SocketAddr> = (host, 443u16)
        .to_socket_addrs()
        .map_err(|e| format!("{host}: {e}"))?
        .collect();
    let Some(first) = all.first() else {
        return Err(format!("{host} answered no address"));
    };
    for a in &all {
        if let Some(why) = address_refused(a.ip()) {
            return Err(format!("{host} resolves to {} ({why})", a.ip()));
        }
    }
    Ok(first.ip())
}

/// The host exactly as the URL writes it, for `--resolve`. [`host_of`] strips a trailing dot
/// for the policy, but curl matches a pin against the request's own host, dot and all - a pin
/// written without the dot is ignored and curl resolves the name a second time.
fn url_host(url: &str) -> Result<String, String> {
    let auth = raw_authority(url)?;
    let authority = match auth.rfind('@') {
        Some(at) => &auth[at + 1..],
        None => auth,
    };
    let host = match authority.strip_prefix('[') {
        Some(bracketed) => bracketed.split(']').next().unwrap_or(""),
        None => match authority.find(':') {
            Some(colon) => &authority[..colon],
            None => authority,
        },
    };
    if host.is_empty() {
        return Err(format!("{url}: no host to ask"));
    }
    Ok(host.to_string())
}

/// The whole curl line for one picture: [`fetch_args`] plus the `--resolve` pin for the address
/// that was checked. Built apart from the process so a test can read the pin without curl.
pub fn pinned_args(url: &str, addr: std::net::IpAddr, out: &Path) -> Result<Vec<String>, String> {
    let mut args = fetch_args(url, out);
    let host = url_host(url)?;
    // `man curl` documents the bracketed form for a v6 address; 8.18 takes a bare one, but
    // the pin need not be at the mercy of a curl that does not.
    let pinned = match addr {
        std::net::IpAddr::V6(_) => format!("[{addr}]"),
        std::net::IpAddr::V4(_) => addr.to_string(),
    };
    if let Some(at) = args.len().checked_sub(1) {
        args.insert(at, format!("{host}:443:{pinned}"));
        args.insert(at, "--resolve".to_string());
    }
    Ok(args)
}

impl Fetch for Curl {
    fn fetch(&self, url: &str, out: &Path) -> Result<(), String> {
        crate::update::require_https(url)?;
        let host = host_of(url)?;
        let addr = checked_address(&host)?;
        let tmp = partial_path(out);
        // Pin the connection to the address that was checked: without it curl resolves the name
        // again and a second answer could be one the policy refused a moment ago.
        let args = pinned_args(url, addr, &tmp)?;
        let run = std::process::Command::new("curl")
            .args(&args)
            .output()
            .map_err(|e| format!("curl: {e}"))?;
        if !run.status.success() {
            return refuse(&tmp, curl_error(run.status.code()));
        }
        let written = String::from_utf8_lossy(&run.stdout).into_owned();
        if let Err(e) = check_written(url, &written) {
            return refuse(&tmp, e);
        }
        // The bytes land in the cache only when the poll has said they are a picture worth
        // drawing; here they only have to be there and not be a partial transfer.
        if !tmp.is_file() {
            return refuse(&tmp, "nothing came back".to_string());
        }
        std::fs::rename(&tmp, out).map_err(|e| {
            let _ = std::fs::remove_file(&tmp);
            format!("{}: {e}", out.display())
        })
    }
}

/// A name for what is still arriving, beside the file it will become: the same pid-and-counter
/// shape as [`super::temp_png`], so two fetches cannot write over one another, and a dot
/// prefix so a directory listing does not offer a half-picture as a cached one.
fn partial_path(out: &Path) -> PathBuf {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let name = out
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "picture".to_string());
    out.with_file_name(format!(".{name}.{}.{}.part", std::process::id(), n))
}

fn refuse(tmp: &Path, why: String) -> Result<(), String> {
    let _ = std::fs::remove_file(tmp);
    Err(why)
}

/// One fetch's ending, from its thread.
enum Done {
    Ok { url: String },
    Failed { url: String, why: String },
}

/// The question the reader has not answered yet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Ask {
    pub url: String,
    pub host: String,
}

impl Ask {
    /// The prompt's label. The host is IN it because the reader is being asked about a host,
    /// and a question that will not name the thing it is asking about is not answerable.
    pub fn label(&self) -> String {
        format!("Fetch pictures from {}? (y or n, remembered) ", self.host)
    }
}

/// The pictures a document named by URL, and what has been learned about them. The editor
/// owns one, calls [`Fetcher::request`] from the render and [`Fetcher::poll`] from the tick;
/// the two never meet, which is the whole of the non-blocking argument.
pub struct Fetcher {
    fetcher: Arc<dyn Fetch>,
    cache: PathBuf,
    hosts: Hosts,
    /// A test's own cap; the machine's is [`MAX_BYTES`].
    max_bytes: u64,
    /// Every target this session has been asked about, so a redraw does not re-ask, re-queue
    /// or re-flash for a reference it has already answered.
    seen: HashSet<String>,
    /// Resolved against the policy and waiting for a slot.
    queue: Vec<String>,
    /// Waiting for the reader to answer about their host.
    waiting: Vec<String>,
    ask: Option<Ask>,
    in_flight: usize,
    tx: Sender<Done>,
    rx: Receiver<Done>,
    ready: HashMap<String, PathBuf>,
    failed: HashMap<String, String>,
    /// What to say, once, when the editor next speaks. A refusal the reader is never told
    /// about reads as a picture that simply is not there.
    say: Vec<String>,
}

impl Default for Fetcher {
    fn default() -> Fetcher {
        Fetcher::with(Arc::new(Curl), cache_dir(), Hosts::at(&host_file()))
    }
}

impl Fetcher {
    pub fn new() -> Fetcher {
        Fetcher::default()
    }

    /// A fetcher with the pieces named: what pulls, where bytes go, where answers live. Every
    /// test comes through here with a temp dir and a stand-in puller, so no test needs a
    /// network and none writes into anyone's cache.
    pub fn with(fetcher: Arc<dyn Fetch>, cache: PathBuf, hosts: Hosts) -> Fetcher {
        let (tx, rx) = std::sync::mpsc::channel();
        Fetcher {
            fetcher,
            cache,
            hosts,
            max_bytes: MAX_BYTES,
            seen: HashSet::new(),
            queue: Vec::new(),
            waiting: Vec::new(),
            ask: None,
            in_flight: 0,
            tx,
            rx,
            ready: HashMap::new(),
            failed: HashMap::new(),
            say: Vec::new(),
        }
    }

    /// The cap a picture has to fit. A test names its own rather than writing 9 MiB.
    pub fn set_max_bytes(&mut self, n: u64) {
        self.max_bytes = n;
    }

    pub fn cache_dir(&self) -> &Path {
        &self.cache
    }

    pub fn hosts(&self) -> &Hosts {
        &self.hosts
    }

    /// Ask for a target, without waiting for it. A path is the disk reader's and says nothing
    /// here; a URL already in the cache is ready before this returns; anything else is
    /// queued, parked behind a question, or answered with a sentence.
    pub fn request(&mut self, target: &str) {
        let (url, host) = match classify(target) {
            Target::Local => return,
            Target::Allowed { url, .. } => (url, None),
            Target::Other { url, host } => (url, Some(host)),
            Target::Rejected(why) => {
                if self.seen.insert(target.to_string()) {
                    self.say.push(format!("{target}: {why}"));
                }
                return;
            }
        };
        if !self.seen.insert(url.clone()) {
            return;
        }
        let path = cache_path(&self.cache, &url);
        if self.usable(&path).is_ok() {
            self.ready.insert(url, path);
            return;
        }
        // A host the reader has already answered about needs no question; a refused host is
        // ended here, before any request is made, which is the only order that matters.
        if let Some(host) = &host {
            match self.hosts.answer(host) {
                None => {
                    self.waiting.push(url);
                    return;
                }
                Some(false) => {
                    let why = format!("{host}: you said no to fetching from it");
                    self.failed.insert(url, why.clone());
                    self.say.push(why);
                    return;
                }
                Some(true) => {}
            }
        }
        self.queue.push(url);
    }

    /// Collect what has arrived, start what may start, and surface the one question. True
    /// when the screen should change; a fetch ending is the only event that is not otherwise
    /// visible, and this is where a preview learns to draw a picture it skipped.
    pub fn poll(&mut self) -> bool {
        let mut changed = false;
        loop {
            match self.rx.try_recv() {
                Ok(Done::Ok { url }) => {
                    self.in_flight -= 1;
                    changed = true;
                    let path = cache_path(&self.cache, &url);
                    match self.usable(&path) {
                        Ok(()) => {
                            self.ready.insert(url, path);
                        }
                        Err(why) => {
                            let _ = std::fs::remove_file(&path);
                            self.failed.insert(url, why.clone());
                            self.say.push(why);
                        }
                    }
                }
                Ok(Done::Failed { url, why }) => {
                    self.in_flight -= 1;
                    changed = true;
                    self.failed.insert(url, why.clone());
                    self.say.push(why);
                }
                Err(TryRecvError::Empty) => break,
                // Not reachable while `self.tx` is alive, and harmless if it were.
                Err(TryRecvError::Disconnected) => break,
            }
        }
        self.start_queued();
        if self.ask.is_none()
            && let Some(a) = self.next_ask()
        {
            self.ask = Some(a);
            changed = true;
        }
        changed
    }

    /// The question to put, if one is owed: the first parked reference whose host the reader
    /// has not answered. One at a time, because the prompt row holds one question.
    fn next_ask(&self) -> Option<Ask> {
        for url in &self.waiting {
            let Ok(host) = host_of(url) else { continue };
            if self.hosts.answer(&host).is_none() {
                return Some(Ask {
                    url: url.clone(),
                    host,
                });
            }
        }
        None
    }

    /// The question the reader has not answered.
    pub fn ask(&self) -> Option<&Ask> {
        self.ask.as_ref()
    }

    /// Answer it. The answer is written down BEFORE anything is fetched, so a rano that dies
    /// in the next second has not lost the decision.
    pub fn answer(&mut self, yes: bool) {
        let Some(ask) = self.ask.take() else { return };
        if let Err(e) = self.hosts.set(&ask.host, yes) {
            self.say.push(e);
        }
        let mine: Vec<String> = self
            .waiting
            .iter()
            .filter(|u| host_of(u).ok().as_deref() == Some(ask.host.as_str()))
            .cloned()
            .collect();
        self.waiting.retain(|u| !mine.contains(u));
        for url in mine {
            if yes {
                self.queue.push(url);
                continue;
            }
            let why = format!("{}: you said no to fetching from it", ask.host);
            self.failed.insert(url, why.clone());
            self.say.push(why);
        }
    }

    /// The cached file for a target, once it has arrived and fitted.
    pub fn ready(&self, target: &str) -> Option<&Path> {
        self.ready.get(&cache_key(target)).map(|p| p.as_path())
    }

    /// Why a target will not be drawn, once that is known.
    pub fn failure(&self, target: &str) -> Option<&str> {
        self.failed.get(&cache_key(target)).map(|s| s.as_str())
    }

    /// Whether this target is somewhere between `request` and an answer: queued, in flight,
    /// or waiting on the reader. A reference still on its way is not one this machine cannot
    /// decode, and only that difference decides whether a `<picture>` should fall back.
    ///
    /// Written as `seen && !ready && !failed` rather than reading the queue: every state a
    /// `seen` url can end in today is `ready` or `failed`, so a new state that parks a
    /// reference must end it in one of those, or it reads as pending for ever and silently
    /// suppresses the fallback.
    pub fn pending(&self, target: &str) -> bool {
        let url = match classify(target) {
            Target::Allowed { url, .. } | Target::Other { url, .. } => url,
            Target::Local | Target::Rejected(_) => return false,
        };
        self.seen.contains(&url)
            && !self.ready.contains_key(&url)
            && !self.failed.contains_key(&url)
    }

    /// What to say to the reader, drained so each refusal is said once.
    pub fn take_say(&mut self) -> Vec<String> {
        std::mem::take(&mut self.say)
    }

    /// Anything still owed — a slot, a thread, or an answer.
    pub fn busy(&self) -> bool {
        self.in_flight > 0
            || !self.queue.is_empty()
            || !self.waiting.is_empty()
            || self.ask.is_some()
    }

    fn start_queued(&mut self) {
        while self.in_flight < MAX_IN_FLIGHT {
            let Some(url) = self.queue.first().cloned() else {
                break;
            };
            self.queue.remove(0);
            self.start_one(url);
        }
    }

    fn start_one(&mut self, url: String) {
        if let Err(e) = std::fs::create_dir_all(&self.cache) {
            let why = format!("{}: {e}", self.cache.display());
            self.failed.insert(url, why.clone());
            self.say.push(why);
            return;
        }
        let out = cache_path(&self.cache, &url);
        let fetcher = Arc::clone(&self.fetcher);
        let tx = self.tx.clone();
        let asked = url.clone();
        self.in_flight += 1;
        // `Builder::spawn` returns a Result where `thread::spawn` panics: a thread that cannot
        // start would otherwise leave its slot counted for ever and wedge the cap of three.
        let spawned = std::thread::Builder::new().spawn(move || {
            let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                fetcher.fetch(&asked, &out)
            }));
            let _ = tx.send(match ended {
                Ok(Ok(())) => Done::Ok { url: asked },
                Ok(Err(why)) => Done::Failed { url: asked, why },
                Err(_) => Done::Failed {
                    url: asked,
                    why: "the fetch thread panicked".to_string(),
                },
            });
        });
        if let Err(e) = spawned {
            self.in_flight -= 1;
            let why = format!("{url}: the fetch thread could not start: {e}");
            self.failed.insert(url, why.clone());
            self.say.push(why);
        }
    }

    /// What the cache holds is only a picture if it is there, a file, not empty, and inside
    /// the cap. The cap is re-checked on a hit as well as on an arrival: `--max-filesize`
    /// bounds a transfer the server described honestly, and this bounds what is on the disk
    /// whatever wrote it.
    fn usable(&self, path: &Path) -> Result<(), String> {
        let meta = std::fs::metadata(path).map_err(|e| format!("{}: {e}", path.display()))?;
        if !meta.is_file() {
            return Err(format!("{} is not a file", path.display()));
        }
        if meta.len() == 0 {
            return Err("nothing came back".to_string());
        }
        if meta.len() > self.max_bytes {
            return Err(format!(
                "it is {}: too large to draw (the cap is {})",
                human(meta.len()),
                human(self.max_bytes)
            ));
        }
        Ok(())
    }
}

/// A size in the unit a reader reads: a picture that is 3 MiB is not "3145728 bytes" and a
/// test's 4 KiB over-cap file is not "0 MiB".
fn human(n: u64) -> String {
    if n >= 1024 * 1024 {
        format!("{} MiB", n / (1024 * 1024))
    } else {
        format!("{} KiB", n.div_ceil(1024))
    }
}

/// The key a target is remembered under: the address to ask, so the two spellings of a
/// github reference share one picture and one decision.
fn cache_key(target: &str) -> String {
    match classify(target) {
        Target::Allowed { url, .. } | Target::Other { url, .. } => url,
        _ => target.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use std::sync::mpsc::channel;

    struct TempDir(PathBuf);
    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    /// One directory per call, so the suite's parallel tests never share a cache.
    fn temp_dir(tag: &str) -> TempDir {
        static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = N.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let d =
            std::env::temp_dir().join(format!("rano_fetch_{}_{}_{}", tag, std::process::id(), n));
        std::fs::create_dir_all(&d).unwrap();
        TempDir(d)
    }

    /// A puller that answers what the test wrote, and keeps a record of every address it was
    /// asked for — the record being the thing the policy tests read.
    struct Stub {
        asked: Mutex<Vec<String>>,
        /// Signalled on entry to `fetch`, so a test knows a fetch has begun.
        entered: Option<Sender<()>>,
        /// Held: a fetch parks here until the test releases it. A `Receiver` is `Send` and not
        /// `Sync`, and `Fetch` needs both.
        release: Mutex<Option<Receiver<()>>>,
        body: Vec<u8>,
        fail: Option<String>,
    }

    /// The default stub ANSWERS with a picture: an empty body is a refusal this module acts on
    /// (nothing came back), so a test that wants a fetch to succeed cannot start from a default.
    impl Default for Stub {
        fn default() -> Self {
            Stub {
                asked: Mutex::new(Vec::new()),
                entered: None,
                release: Mutex::new(None),
                body: png_bytes(),
                fail: None,
            }
        }
    }

    impl Fetch for Stub {
        fn fetch(&self, url: &str, out: &Path) -> Result<(), String> {
            self.asked.lock().unwrap().push(url.to_string());
            if let Some(tx) = &self.entered {
                let _ = tx.send(());
            }
            // The floor is what makes "nothing has been written yet" a fact rather than a
            // race: 250 ms must pass before this can write, and the test looks long before.
            let parked = self.release.lock().unwrap().take();
            if let Some(rx) = parked {
                let _ = rx.recv_timeout(Duration::from_millis(250));
            }
            if let Some(why) = &self.fail {
                return Err(why.clone());
            }
            std::fs::write(out, &self.body).map_err(|e| e.to_string())
        }
    }

    fn png_bytes() -> Vec<u8> {
        b"\x89PNG\r\n\x1a\nIHDR-not-really-a-picture-but-bytes".to_vec()
    }

    /// A fetcher over a temp cache and a temp answer file, with a puller the test named.
    fn fetcher(stub: Arc<Stub>) -> (Fetcher, TempDir) {
        let d = temp_dir("fetch");
        let cache = cache_dir_under(&d.0);
        let hosts = Hosts::at(&d.0.join("image-hosts"));
        (Fetcher::with(stub, cache, hosts), d)
    }

    /// The addresses a github reference can be written as, and the one it must be asked of.
    #[test]
    fn a_github_reference_is_fetched_without_a_question() {
        for host in ALLOWED_HOSTS {
            let url = format!("https://{host}/a/b.png");
            assert_eq!(
                classify(&url),
                Target::Allowed {
                    url: url.clone(),
                    host: host.to_string()
                },
                "{url}"
            );
        }
        // Whole, not a suffix, and not case: every one of these is the same string with a
        // github name at one end of it.
        for lookalike in [
            "https://raw.githubusercontent.com.evil.test/a.png",
            "https://notgithub.com/a.png",
            "https://evil-github.com/a.png",
            "https://github.com.evil.test/a.png",
            "https://user-at-github.com/a.png",
        ] {
            let host = host_of(lookalike).unwrap();
            assert!(
                !ALLOWED_HOSTS.contains(&host.as_str()),
                "{lookalike} reads as {host}"
            );
            assert!(
                matches!(classify(lookalike), Target::Other { .. }),
                "{lookalike}"
            );
        }
        // Case is not a policy: `RAW.GITHUBUSERCONTENT.COM` is the same host.
        assert_eq!(
            host_of("https://RAW.GITHUBUSERCONTENT.COM/a.png").unwrap(),
            "raw.githubusercontent.com"
        );
        assert!(matches!(
            classify("https://avatars.githubusercontent.com/u/1?v=4"),
            Target::Allowed { .. }
        ));
    }

    /// The shapes in which the host a reader typed is not the host a request goes to.
    #[test]
    fn the_host_is_the_host_and_not_a_name_wearing_it() {
        // The userinfo does not become the host, and does not hide it either.
        assert_eq!(
            host_of("https://github.com@evil.test/a.png").unwrap(),
            "evil.test"
        );
        assert_eq!(
            host_of("https://user@github.com/a.png").unwrap(),
            "github.com"
        );
        // A backslash in the authority is refused rather than read: curl takes `\` as part of
        // the userinfo, so this URL is `example.com` to curl and would be `raw.githubusercontent.com`
        // to a parser that stopped at the backslash - allowed, pinned, and never matched.
        assert!(
            host_of("https://raw.githubusercontent.com\\@example.com/a.png").is_err(),
            "a backslash in the host was read"
        );
        assert!(
            url_host("https://raw.githubusercontent.com\\@example.com/a.png").is_err(),
            "url_host read a backslash in the host"
        );
        // A trailing root dot is the same name; a port other than 443 is another service.
        assert_eq!(host_of("https://github.com./a.png").unwrap(), "github.com");
        assert_eq!(
            host_of("https://github.com:443/a.png").unwrap(),
            "github.com"
        );
        assert!(host_of("https://github.com:8443/a.png").is_err());
        // An address, not a name: the metadata endpoint of the machine rano is on is a thing a
        // picture reference can name, and a dotted quad is not something to remember a yes
        // about. The leading-zero spelling is the same endpoint to the resolver.
        assert!(host_of("https://169.254.169.254/latest/meta-data").is_err());
        assert!(host_of("https://0251.254.169.254/latest/meta-data").is_err());
        assert!(host_of("https://[fd00::1]/a.png").is_err());
        assert!(host_of("https://[fd00::1]:8443/a.png").is_err());
        assert!(host_of("https:///a.png").is_err(), "no host at all");
        assert!(host_of("https://a b.test/x").is_err());
        // Not https at all: refused, and never retried as a path.
        assert!(matches!(
            classify("http://raw.githubusercontent.com/a.png"),
            Target::Rejected(_)
        ));
        assert!(matches!(
            classify("ftp://x.test/a.png"),
            Target::Rejected(_)
        ));
        assert!(matches!(classify("sun.png"), Target::Local));
        assert!(matches!(classify("./img/sun.png"), Target::Local));
        assert!(matches!(classify("~/pics/sun.png"), Target::Local));
    }

    /// The two `github.com` shapes a person pastes, rewritten to the host that answers with
    /// bytes; everything else, including the release-asset form, left as it was.
    #[test]
    fn a_github_link_becomes_the_address_that_answers_without_a_redirect() {
        assert_eq!(
            canonical("https://github.com/o/r/raw/main/img/a.png"),
            "https://raw.githubusercontent.com/o/r/main/img/a.png"
        );
        assert_eq!(
            canonical("https://github.com/o/r/blob/main/img/a.png"),
            "https://raw.githubusercontent.com/o/r/main/img/a.png"
        );
        // A ref may itself hold a `/`, and the raw host's layout carries it the same way.
        assert_eq!(
            canonical("https://github.com/o/r/raw/feature/x/img/a.png"),
            "https://raw.githubusercontent.com/o/r/feature/x/img/a.png"
        );
        // A release asset is served from a signed address nobody can derive: not rewritten,
        // so it answers 302 and is refused rather than followed.
        let release = "https://github.com/o/r/releases/download/v1/a.png";
        assert_eq!(canonical(release), release);
        // Not a repo path at all.
        assert_eq!(canonical("https://github.com/o"), "https://github.com/o");
        assert_eq!(
            canonical("https://example.com/o/r/raw/a.png"),
            "https://example.com/o/r/raw/a.png"
        );
        // And the rewrite is what the policy sees, so the ask is about the raw host.
        assert_eq!(
            classify("https://github.com/o/r/raw/main/a.png"),
            Target::Allowed {
                url: "https://raw.githubusercontent.com/o/r/main/a.png".to_string(),
                host: "raw.githubusercontent.com".to_string()
            }
        );
    }

    /// The exact request, read without running it. `-q` first so `~/.curlrc` is never read,
    /// no `-L` anywhere in any bundle, and the byte and time budgets of a preview.
    #[test]
    fn the_curl_line_is_the_hardened_one_and_follows_nothing() {
        let out = Path::new("/tmp/somewhere/a.png");
        let args = fetch_args("https://raw.githubusercontent.com/o/r/main/a.png", out);
        assert_eq!(args.first().map(String::as_str), Some("-q"), "{args:?}");
        assert!(
            !args
                .iter()
                .any(|a| a == "-L"
                    || (a.starts_with('-') && !a.starts_with("--") && a.contains('L'))),
            "a redirect follow flag is in {args:?}"
        );
        let has = |pair: &[&str]| {
            args.windows(pair.len())
                .any(|w| w.iter().map(|s| s.as_str()).eq(pair.iter().copied()))
        };
        for pair in [
            &["--proto", "=https"][..],
            &["--proto-redir", "=https"][..],
            &["--tlsv1.2"][..],
            &["--max-redirs", "0"][..],
            &["--max-time", "10"][..],
            &["--max-filesize", "8388608"][..],
            // A glob in a URL is a fan-out of transfers under one write-out; see fetch_args.
            &["-g"][..],
        ] {
            assert!(has(pair), "{pair:?} missing from {args:?}");
        }
        assert!(has(&["-o", "/tmp/somewhere/a.png"]), "{args:?}");
        assert!(has(&["-w", WRITE_OUT]), "{args:?}");
        assert_eq!(
            args.last().map(String::as_str),
            Some("https://raw.githubusercontent.com/o/r/main/a.png")
        );
        // The one place those shared flags are written is the self-update's, asked not to
        // follow: `-fsS` without the `L`.
        assert_eq!(crate::update::curl_args(false)[1], "-fsS");
        assert_eq!(crate::update::curl_args(true)[1], "-fsSL");
        // curl's own byte refusal says which cap it was.
        assert_eq!(curl_error(Some(63)), "over the 8 MiB cap");
        assert_eq!(curl_error(Some(22)), "curl exited 22");
    }

    /// The redirect check, which is the one a careless implementation gets wrong. Measured on
    /// this box with the flags above: a 302 comes back `code=302`, empty body, **exit 0**, so
    /// a successful curl says nothing and the write-out is the only answer.
    #[test]
    fn a_redirect_leaves_the_allowlist_and_is_not_fetched() {
        // An allowlisted address answering 302: nothing arrived, and nothing is drawn.
        let e = check_written(
            "https://github.com/o/r/raw/main/a.png",
            "302 https://raw.githubusercontent.com/o/r/main/a.png",
        )
        .unwrap_err();
        assert!(e.contains("HTTP 302"), "{e}");
        assert!(e.contains("redirect is not followed"), "{e}");
        // The request ending on a host nobody approved: refused even with a 200, because the
        // host check is the second guard and not the first one's spare.
        let e = check_written(
            "https://raw.githubusercontent.com/o/r/main/a.png",
            "200 https://evil.test/a.png",
        )
        .unwrap_err();
        assert!(e.contains("evil.test"), "{e}");
        // curl normalises an empty path; that is not a redirect out of the allowlist.
        assert!(check_written("https://x.test", "200 https://x.test/").is_ok());
        assert!(check_written("https://x.test/a.png", "200 https://X.TEST/a.png").is_ok());
        assert!(check_written("https://x.test/a.png", "200 https://x.test/a.png").is_ok());
        // A 404 and a 500 are not pictures either, and neither is an answer with no status.
        assert!(check_written("https://x.test/a.png", "404 https://x.test/a.png").is_err());
        assert!(check_written("https://x.test/a.png", "500 https://x.test/a.png").is_err());
        assert!(check_written("https://x.test/a.png", "").is_err());
        assert!(check_written("https://x.test/a.png", "not a status https://x.test").is_err());
    }

    /// A missing picture and a moved one are different news, and the reader cannot act on the
    /// wrong one: a 404 is a link to fix, a 302 is a link that was never fetched.
    #[test]
    fn a_404_and_a_redirect_are_said_differently() {
        let e = check_written("https://x.test/a.png", "404 https://x.test/a.png").unwrap_err();
        assert!(e.contains("HTTP 404"), "{e}");
        assert!(!e.contains("redirect"), "a 404 is not a redirect: {e}");
        let e = check_written("https://x.test/a.png", "500 https://x.test/a.png").unwrap_err();
        assert!(
            !e.contains("redirect"),
            "a 500 is not a redirect either: {e}"
        );
        // The 3xx keeps the sentence that explains it, because there the reader's address
        // really did hold a pointer instead of a picture.
        let e = check_written("https://x.test/a.png", "302 https://other.test/a.png").unwrap_err();
        assert!(e.contains("HTTP 302"), "{e}");
        assert!(e.contains("a redirect is not followed"), "{e}");
    }

    /// Git LFS media, in the whole layer: a repository that keeps its pictures in LFS answers
    /// every raw reference from this host, so an LFS README would be asked about once per
    /// repository without the entry - and asked about at all is what an allowlisted host is
    /// never.
    #[test]
    fn the_lfs_media_host_needs_no_question() {
        let url = "https://media.githubusercontent.com/media/o/r/main/docs/shot.png";
        assert_eq!(
            classify(url),
            Target::Allowed {
                url: url.to_string(),
                host: "media.githubusercontent.com".to_string()
            }
        );
        let stub = Arc::new(Stub::default());
        let (mut f, _d) = fetcher(Arc::clone(&stub));
        f.request(url);
        assert!(f.ask().is_none(), "an allowlisted host owes no question");
        for _ in 0..500 {
            if f.poll() && f.ready(url).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.ready(url).is_some(), "fetched without being asked");
        assert_eq!(stub.asked.lock().unwrap().len(), 1, "{:?}", stub.asked);
    }

    #[test]
    fn the_answer_is_remembered_per_host_and_keeps_what_it_did_not_write() {
        let d = temp_dir("hosts");
        let file = d.0.join("image-hosts");
        std::fs::write(&file, "# my own note\nallow kept.test\n").unwrap();
        let mut hosts = Hosts::at(&file);
        assert_eq!(hosts.answer("kept.test"), Some(true));
        assert_eq!(hosts.answer("absent.test"), None);
        hosts.set("Example.COM", false).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains("# my own note"), "{text}");
        assert!(text.contains("allow kept.test"), "{text}");
        assert!(text.contains("deny example.com"), "{text}");
        assert_eq!(hosts.answer("example.com"), Some(false));
        // A second answer about the same host replaces the line where it stands rather than
        // leaving the file holding two answers about one host.
        hosts.set("example.com", true).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(text.matches("example.com").count(), 1, "{text}");
        assert!(text.contains("allow example.com"), "{text}");
        // A line that is not an answer is not read as one, and a missing file is no answers.
        assert_eq!(host_line("maybe example.com"), None);
        assert_eq!(host_line("# deny example.com"), None);
        assert_eq!(host_line("allow"), None);
        assert_eq!(Hosts::at(&d.0.join("nowhere")).answer("x.test"), None);
    }

    /// A hand-kept answer file is not rewritten into another line ending: editing one host
    /// leaves every other line's terminator where it was.
    #[test]
    fn the_answer_file_keeps_a_crlf_line_ending() {
        let d = temp_dir("crlf");
        let file = d.0.join("image-hosts");
        std::fs::write(&file, "# note\r\nallow kept.test\r\n").unwrap();
        let mut hosts = Hosts::at(&file);
        hosts.set("new.test", false).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text, "# note\r\nallow kept.test\r\ndeny new.test\r\n",
            "a CRLF file was rewritten with LF: {text:?}"
        );
        hosts.set("kept.test", false).unwrap();
        let text = std::fs::read_to_string(&file).unwrap();
        assert_eq!(
            text, "# note\r\ndeny kept.test\r\ndeny new.test\r\n",
            "{text:?}"
        );
    }

    /// The policy is on a name, but the fetch leaves by an address: a name resolving to
    /// loopback, the local network or the cloud metadata endpoint is refused before curl runs.
    #[test]
    fn a_name_pointing_off_the_public_internet_is_refused() {
        use std::net::IpAddr;
        let ip = |s: &str| s.parse::<IpAddr>().unwrap();
        for addr in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.1",
            "192.168.1.1",
            "169.254.169.254",
            "0.0.0.0",
            "::1",
            "fe80::1",
            "fc00::1",
            "::",
            // IPv4-mapped IPv6: an address in a v6 coat reaches the same loopback/metadata.
            "::ffff:127.0.0.1",
            "::ffff:169.254.169.254",
            "::ffff:10.0.0.1",
        ] {
            assert!(address_refused(ip(addr)).is_some(), "{addr} was allowed");
        }
        for addr in ["140.82.121.3", "2606:50c0:8000::153"] {
            assert_eq!(address_refused(ip(addr)), None, "{addr} was refused");
        }
    }

    /// The pin curl is given is keyed by the host the URL writes, dot and all: curl matches a
    /// `--resolve` entry against the request's own host, so a pin on the stripped name is
    /// ignored and curl resolves the name a second time.
    #[test]
    fn the_pin_is_keyed_by_the_host_the_url_writes() {
        let out = Path::new("/tmp/somewhere/a.png");
        let addr: std::net::IpAddr = "140.82.121.3".parse().unwrap();
        let dotted = pinned_args("https://lab2x1.h.khaprov.com./a.png", addr, out).unwrap();
        let at = dotted.iter().position(|a| a == "--resolve").expect("a pin");
        assert_eq!(
            dotted.get(at + 1).map(String::as_str),
            Some("lab2x1.h.khaprov.com.:443:140.82.121.3"),
            "{dotted:?}"
        );
        let plain = pinned_args("https://lab2x1.h.khaprov.com/a.png", addr, out).unwrap();
        let at = plain.iter().position(|a| a == "--resolve").expect("a pin");
        assert_eq!(
            plain.get(at + 1).map(String::as_str),
            Some("lab2x1.h.khaprov.com:443:140.82.121.3"),
            "{plain:?}"
        );
        // curl matches the pin's key case-insensitively: measured on 8.18, this pin sent an
        // uppercase URL to the pinned address. So the pin keeps the URL's own case.
        let shouted = pinned_args("https://LAB2X1.H.KHAPROV.COM/a.png", addr, out).unwrap();
        let at = shouted
            .iter()
            .position(|a| a == "--resolve")
            .expect("a pin");
        assert_eq!(
            shouted.get(at + 1).map(String::as_str),
            Some("LAB2X1.H.KHAPROV.COM:443:140.82.121.3"),
            "{shouted:?}"
        );
        // A v6 address is presented bracketed: `man curl` documents that form, and the pin
        // need not depend on a curl that also takes a bare one.
        let v6: std::net::IpAddr = "2606:50c0:8000::153".parse().unwrap();
        let pin6 = pinned_args("https://lab2x1.h.khaprov.com/a.png", v6, out).unwrap();
        let at = pin6.iter().position(|a| a == "--resolve").expect("a pin");
        assert_eq!(
            pin6.get(at + 1).map(String::as_str),
            Some("lab2x1.h.khaprov.com:443:[2606:50c0:8000::153]"),
            "{pin6:?}"
        );
    }

    /// `url_host` is the raw authority that `host_of` normalises: the two must split every URL
    /// the same way, or the pin is keyed on something other than the host curl will ask for.
    #[test]
    fn url_host_is_the_raw_form_of_host_of() {
        for url in [
            "https://github.com/a.png",
            "https://GitHub.COM/a.png",
            "https://github.com./a.png",
            "https://github.com:443/a.png",
            "https://user@github.com/a.png",
            "https://github.com@evil.test/a.png",
            "https://raw.githubusercontent.com/o/r/main/a.png?x=1",
            "https://github.com#frag",
            "https://github.com?q",
        ] {
            let host = host_of(url).unwrap();
            let raw = url_host(url).unwrap();
            assert_eq!(
                raw.trim_end_matches('.').to_ascii_lowercase(),
                host,
                "{url}: url_host {raw:?} vs host_of {host:?}"
            );
        }
    }

    /// The cache is the reader's, outside the project tree, and a URL cannot name its way out
    /// of it.
    #[test]
    fn the_cache_is_the_readers_own_and_outside_the_project_tree() {
        let d = temp_dir("cache");
        let dir = cache_dir_under(&d.0);
        let path = cache_path(&dir, "https://raw.githubusercontent.com/o/r/main/a.png");
        assert!(path.starts_with(&dir), "{path:?}");
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        assert!(name.ends_with(".png"), "{name}");
        let hex = name.trim_end_matches(".png");
        assert_eq!(hex.len(), 64, "{name}");
        assert!(hex.chars().all(|c| c.is_ascii_hexdigit()), "{name}");
        // The machine's own cache is the reader's, not this checkout's.
        let home = cache_dir();
        assert!(
            !home.starts_with(env!("CARGO_MANIFEST_DIR")),
            "{} is inside the project tree",
            home.display()
        );
        assert!(home.ends_with("rano/images"), "{}", home.display());
        // A URL written to escape a directory cannot: the name is a digest and one extension,
        // and two different URLs are two different files.
        let escape = cache_path(&dir, "https://x.test/../../../../etc/passwd");
        assert_eq!(escape.parent(), Some(dir.as_path()), "{escape:?}");
        assert!(!escape.to_string_lossy().contains("passwd"), "{escape:?}");
        assert_ne!(
            cache_path(&dir, "https://x.test/a/x.png"),
            cache_path(&dir, "https://x.test/b/x.png")
        );
        assert_ne!(
            cache_path(&dir, "https://x.test/a.png"),
            cache_path(&dir, "https://x.test/a.png?x=1")
        );
        // The extension survives, because a `.jpg` needs the converter that reads a `.jpg`.
        // `Path::ends_with` compares whole components, so the name is read as a string.
        let jpg = cache_path(&dir, "https://x.test/a.JPG");
        let jpg = jpg.file_name().unwrap().to_string_lossy().into_owned();
        assert!(jpg.ends_with(".jpg"), "{jpg}");
        let none = cache_path(&dir, "https://x.test/no-extension");
        let none = none.file_name().unwrap().to_string_lossy().into_owned();
        assert!(none.ends_with(".img"), "{none}");
    }

    /// A host nobody named is asked about ONCE, however many pictures it holds, and the answer
    /// outlives the fetcher that asked.
    #[test]
    fn one_question_per_host_and_the_answer_outlives_the_question() {
        let d = temp_dir("asked");
        let hosts_file = d.0.join("image-hosts");
        let stub = Arc::new(Stub::default());
        let mut f = Fetcher::with(
            Arc::clone(&stub) as Arc<dyn Fetch>,
            cache_dir_under(&d.0),
            Hosts::at(&hosts_file),
        );
        let a = "https://example.com/one.png";
        let b = "https://example.com/two.png";
        f.request(a);
        f.request(b);
        assert!(f.poll(), "the question is what the poll surfaces");
        assert_eq!(f.ask().map(|q| q.host.as_str()), Some("example.com"));
        assert!(f.ask().map(|q| q.label()).unwrap().contains("example.com"));
        assert!(
            stub.asked.lock().unwrap().is_empty(),
            "asked before an answer"
        );
        f.answer(true);
        assert!(
            f.ask().is_none(),
            "one question per host, not one per picture"
        );
        // Both pictures went out on the strength of the one answer.
        for _ in 0..500 {
            if f.poll() && f.ready(a).is_some() && f.ready(b).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.ready(a).is_some(), "the answer was yes");
        assert!(f.ready(b).is_some(), "one answer, both pictures");
        assert_eq!(stub.asked.lock().unwrap().len(), 2, "{:?}", stub.asked);
        assert!(
            std::fs::read_to_string(&hosts_file)
                .unwrap()
                .contains("allow example.com"),
            "the answer was not written down when it was given"
        );
        // A second fetcher over the same answer file asks nothing at all, and fetches on the
        // strength of the answer it read there.
        let stub2 = Arc::new(Stub::default());
        let mut g = Fetcher::with(
            Arc::clone(&stub2) as Arc<dyn Fetch>,
            cache_dir_under(&d.0),
            Hosts::at(&hosts_file),
        );
        g.request("https://example.com/three.png");
        assert!(g.ask().is_none(), "the answer was not remembered");
        for _ in 0..500 {
            if g.poll() && g.ready("https://example.com/three.png").is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(g.ready("https://example.com/three.png").is_some());
    }

    /// The same, answered no: the question is not asked again, and nothing is fetched.
    #[test]
    fn a_host_that_was_refused_is_never_fetched() {
        let d = temp_dir("refused");
        let file = d.0.join("image-hosts");
        std::fs::write(&file, "deny example.com\n").unwrap();
        let stub = Arc::new(Stub::default());
        let mut f = Fetcher::with(
            Arc::clone(&stub) as Arc<dyn Fetch>,
            cache_dir_under(&d.0),
            Hosts::at(&file),
        );
        let url = "https://example.com/one.png";
        f.request(url);
        // Nothing arrived and nothing is owed: a refused host does not even ask.
        assert!(!f.poll());
        assert!(
            stub.asked.lock().unwrap().is_empty(),
            "a refused host was fetched"
        );
        assert!(f.ready(url).is_none());
        let why = f.failure(url).unwrap_or("no reason given");
        assert!(why.contains("you said no"), "{why}");
        // The reason is said once, not on every redraw.
        assert_eq!(f.take_say().len(), 1);
        f.request(url);
        assert!(f.take_say().is_empty(), "said twice");
        // And a redraw asks nothing either: the reference is answered.
        assert!(f.ask().is_none());
    }

    /// The over-cap case: refused, said, and the bytes are not left standing in the cache.
    #[test]
    fn a_picture_over_the_cap_is_refused_with_a_message_and_not_drawn() {
        let stub = Arc::new(Stub {
            body: vec![7u8; 4096],
            ..Default::default()
        });
        let (mut f, _d) = fetcher(stub);
        f.set_max_bytes(2048);
        let url = "https://raw.githubusercontent.com/o/r/main/a.png";
        f.request(url);
        let path = cache_path(f.cache_dir(), url);
        for _ in 0..500 {
            if f.poll() && (f.ready(url).is_some() || f.failure(url).is_some()) {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.ready(url).is_none(), "a picture over the cap was drawn");
        let why = f.failure(url).unwrap_or("no reason given");
        assert!(why.contains("too large to draw"), "{why}");
        assert!(why.contains("the cap is 2 KiB"), "{why}");
        assert!(!path.exists(), "the over-cap bytes were cached");
        assert_eq!(f.take_say().len(), 1, "the refusal is said to the reader");
    }

    /// A failing puller is a message and no picture, and the fetcher is not left busy.
    #[test]
    fn a_failed_fetch_is_a_message_and_leaves_nothing_behind() {
        let stub = Arc::new(Stub {
            fail: Some("curl exited 6".to_string()),
            ..Default::default()
        });
        let (mut f, _d) = fetcher(stub);
        let url = "https://raw.githubusercontent.com/o/r/main/a.png";
        f.request(url);
        for _ in 0..500 {
            if f.poll() && f.failure(url).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert_eq!(f.failure(url), Some("curl exited 6"));
        assert!(f.ready(url).is_none());
        assert!(!f.busy(), "the fetcher is still waiting for nothing");
    }

    /// The render's call returns before the fetch does, which is the whole reason this is a
    /// queue and not a call.
    #[test]
    fn a_fetch_never_holds_the_render() {
        let (entered_tx, entered_rx) = channel::<()>();
        let (release_tx, release_rx) = channel::<()>();
        let stub = Arc::new(Stub {
            body: png_bytes(),
            entered: Some(entered_tx),
            release: Mutex::new(Some(release_rx)),
            ..Default::default()
        });
        let (mut f, _d) = fetcher(stub);
        let url = "https://raw.githubusercontent.com/o/r/main/a.png";
        let path = cache_path(f.cache_dir(), url);
        f.request(url);
        // The render came back with nothing fetched: the queue is where the work is.
        assert!(f.ready(url).is_none(), "the render waited for the fetch");
        assert!(!path.exists(), "the request fetched inline");
        // The poll starts the queued fetch and returns with nothing new: a started fetch is
        // not a change on the screen, which is the whole shape of the thing.
        assert!(!f.poll(), "the poll claimed a change with nothing arrived");
        // The fetch thread is inside `fetch`, parked: 250 ms must pass before it can write.
        entered_rx
            .recv_timeout(Duration::from_secs(10))
            .expect("the fetch began");
        assert!(!path.exists(), "the parked fetch wrote anyway");
        // And the caller's poll does not wait for it: it returns now, with nothing new.
        assert!(!f.poll(), "the poll waited on the in-flight fetch");
        assert!(f.ready(url).is_none(), "a picture before its bytes");
        assert!(f.busy());
        drop(release_tx);
        for _ in 0..500 {
            if f.poll() && f.ready(url).is_some() {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(f.ready(url).is_some(), "the released fetch never landed");
        assert_eq!(std::fs::read(&path).unwrap(), png_bytes());
        assert!(!f.busy());
        // A redraw of the same reference fetches nothing again: it reads the cache.
        f.request(url);
        assert!(f.ready(url).is_some());
    }
}
