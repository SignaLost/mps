//! `shell.http`: web requests, each on a thread of its own. The answer goes to the plugin's
//! function, or (`to`) its body into a file, which is only there once it's whole.
//!
//! Every site a request reaches is asked about, also those it's sent on to: mps follows redirects itself, one request
//! for each (`run`). A name is looked up here, and the connection goes to exactly what was found, so a site can't lead
//! to a device on the user's network (trust/net.rs) without that being asked about.
//!
//! A connection is kept for a while after an answer (`Line`): the plugin's next request to that server is spared a new one.

use crate::host::trust::net::{self, Host};
use crate::host::trust::permission::Kind;
use crate::host::trust::scope::Want;
use crate::host::{api::files, api::St, Msg, State};
use mlua::{Function, Lua, Table, Value};
use std::io::{Read, Write};
use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc, Condvar, LazyLock, Mutex};
use std::time::{Duration, Instant};
use ureq::http::{header, HeaderName, Method, StatusCode, Uri};
use ureq::unversioned::resolver::{DefaultResolver, ResolvedSocketAddrs, Resolver};
use ureq::unversioned::transport::{DefaultConnector, NextTimeout};

/// the largest answer that isn't written to a file
const MOST: u64 = 64 << 20;
/// how long a request may take, and how long nothing may come for one that goes to a file
const PATIENCE: Duration = Duration::from_secs(30);
/// how often a request is sent on
const MOST_HOPS: usize = 10;
/// how many requests of a plugin a server gets at the same time (as browsers do; downloads into files don't count)
const AT_ONCE: usize = 6;
/// how long a connection is kept for the next request
const KEPT: Duration = Duration::from_secs(15);
/// between two reports of how far it is
const STEP: Duration = Duration::from_millis(100);

/// what came back (statuses like 404 are answers, not errors)
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Body,
}
pub enum Body {
    Here(Vec<u8>),
    /// the path as the plugin gave it, and how many bytes were written
    File(Vec<u8>, u64),
}

pub struct Ask {
    pub method: String,
    pub url: String,
    /// None: 30 s, or with a file as long as something keeps coming
    pub timeout: Option<f64>,
    pub headers: Vec<(String, String)>,
    pub body: Option<Vec<u8>>,
    /// the file the answer goes to, and how the plugin calls it
    pub to: Option<(PathBuf, Vec<u8>)>,
}

/// stops a request that's under way
#[derive(Clone, Default)]
pub struct Stop {
    stopped: Arc<AtomicBool>,
    /// what's connected now
    agent: Arc<Mutex<Option<ureq::Agent>>>,
}
impl Stop {
    fn stop(&self) {
        self.stopped.store(true, Ordering::Release);
        if let Some(a) = self.agent.lock().unwrap().clone() {
            a.shutdown();
        }
    }
    fn stopped(&self) -> Result<(), String> {
        if self.stopped.load(Ordering::Acquire) { Err("stopped".into()) } else { Ok(()) }
    }
    /// connects with this one from now on
    fn with(&self, a: &ureq::Agent) -> Result<(), String> {
        *self.agent.lock().unwrap() = Some(a.clone());
        self.stopped()
    }
    /// it's done with that one; whether another request may have it (this one can't stop it any more)
    fn done(&self) -> bool {
        *self.agent.lock().unwrap() = None;
        self.stopped().is_ok()
    }
}

/// asks the plugins' thread whether a request may go somewhere (and waits, if that asks the user)
pub struct May {
    pub to_host: mpsc::Sender<Msg>,
    /// the request, if it's one a plugin made itself: it may be over by then
    pub id: Option<u64>,
    pub plugin: usize,
    pub what: &'static str,
}
impl May {
    fn go(&self, shown: String, want: Want) -> Result<(), String> {
        let (tell, told) = mpsc::channel();
        let _ = self.to_host.send(Msg::HttpMay { id: self.id, plugin: self.plugin, what: self.what, shown, want, tell });
        told.recv().unwrap_or_else(|_| Err("stopped".into()))
    }
}

/// where a request goes, as far as its address says: Some if that can be asked about before anything is looked up
fn wants(uri: &Uri) -> Option<Want> {
    match net::host(uri.host().unwrap_or("")) {
        Host::Site(h) => Some(Want::Site(h)),
        Host::Device(d) => Some(Want::Device(d)),
        Host::Here(_) => None,
    }
}

fn shown(host: &str, want: &Want) -> String {
    if let Want::Device(d) = want { net::shown(host, d) } else { host.to_string() }
}

/// whether a plugin may make a request to this address, as far as its address says; asks if it must. (`run` asks for
/// what comes to light on the way)
pub fn may_start(s: &mut State, plugin: usize, what: &str, url: &str) -> Result<(), String> {
    let uri = web_address(url)?;
    match wants(&uri) {
        Some(want) => s.permit(plugin, Kind::Network, what, &shown(&host_of(&uri), &want), want),
        None => Ok(()),
    }
}

fn port_of(uri: &Uri) -> u16 {
    uri.port_u16().unwrap_or(if uri.scheme_str() == Some("https") { 443 } else { 80 })
}

fn host_of(uri: &Uri) -> String {
    uri.host().unwrap_or("").trim_end_matches('.').to_ascii_lowercase()
}

fn web_address(url: &str) -> Result<Uri, String> {
    let uri: Uri = url.parse().map_err(|e| format!("\"{url}\" is not a URL ({e})"))?;
    if !matches!(uri.scheme_str(), Some("http") | Some("https")) || uri.host().is_none_or(str::is_empty) {
        return Err(format!("\"{url}\" is not an http or https URL"));
    }
    Ok(uri)
}

/// what was looked up and allowed, for the one host it was looked up for (a proxy's own name is looked up as usual)
#[derive(Debug)]
struct Found {
    host: String,
    at: Arc<Mutex<Vec<SocketAddr>>>,
}
impl Resolver for Found {
    fn resolve(&self, uri: &Uri, config: &ureq::config::Config, timeout: NextTimeout) -> Result<ResolvedSocketAddrs, ureq::Error> {
        if host_of(uri) != self.host {
            // (only ever a proxy: a `Line` is for one host)
            return if config.proxy().is_some() { DefaultResolver::default().resolve(uri, config, timeout) } else { Err(ureq::Error::HostNotFound) };
        }
        let mut out = self.empty();
        // (as many as it holds)
        for a in self.at.lock().unwrap().iter().take(16) {
            out.push(*a);
        }
        if out.is_empty() { Err(ureq::Error::HostNotFound) } else { Ok(out) }
    }
}

/// a name's addresses, `within` this time (the system has no way to stop looking: its thread is left behind)
fn look_up(host: &str, port: u16, within: Duration) -> Result<Vec<SocketAddr>, String> {
    let (tx, rx) = mpsc::channel();
    let name = host.trim_start_matches('[').trim_end_matches(']').to_string();
    std::thread::Builder::new()
        .name("look up".into())
        .spawn(move || {
            let _ = tx.send((name.as_str(), port).to_socket_addrs().map(Iterator::collect));
        })
        .map_err(|e| e.to_string())?;
    match rx.recv_timeout(within) {
        Ok(Ok(l)) => Ok(l),
        Ok(Err(e)) => Err(format!("{host} wasn't found: {e}")),
        Err(_) => Err(format!("looking up {host} took too long")),
    }
}

/// which of the addresses a name has a request may use, and what that takes: a website's, or else one device's here
fn sort_out(all: Vec<SocketAddr>) -> (Vec<SocketAddr>, Option<String>) {
    let (sites, here): (Vec<_>, Vec<_>) = all.into_iter().map(|a| (net::device(a.ip()), a)).partition(|(d, _)| d.is_none());
    if !sites.is_empty() {
        return (sites.into_iter().map(|(_, a)| a).collect(), None);
    }
    // (IPv4 first: that's how people know their devices)
    let Some(id) = here.iter().find(|(_, a)| a.is_ipv4()).or(here.first()).and_then(|(d, _)| d.clone()) else { return (vec![], None) };
    (here.into_iter().filter(|(d, _)| d.as_ref() == Some(&id)).map(|(_, a)| a).collect(), Some(id))
}

/// asks for everything one step of a request needs, and gives the addresses it may connect to, and whose they are if
/// they're a device's here
fn allowed(uri: &Uri, may: &May, proxied: bool, within: Duration, waited: &mut Duration) -> Result<(Vec<SocketAddr>, Option<String>), String> {
    let host = host_of(uri);
    let port = port_of(uri);
    let mut go = |shown: String, want: Want| {
        let t = Instant::now();
        let r = may.go(shown, want);
        *waited += t.elapsed();
        r
    };
    let want = wants(uri);
    // (a site is asked about before its name is looked up: that alone tells it something)
    if let Some(w) = &want {
        go(shown(&host, w), w.clone())?;
    }
    let found = look_up(&host, port, within);
    // (through a proxy, names may only be known there)
    let found = if proxied { found.unwrap_or_default() } else { found? };
    let (at, device) = sort_out(found);
    match (device.clone(), want) {
        (Some(d), Some(Want::Device(w))) if d == w => {}
        (Some(d), _) => {
            go(net::shown(&host, &d), Want::Device(d))?;
        }
        (None, None) => go(host.clone(), Want::Site(host.clone()))?,
        (None, Some(_)) => {}
    }
    Ok((at, device))
}

/// the address a redirect leads to, from the one it came from (RFC 3986, 5.2; without its fragment)
fn onward(from: &Uri, to: &[u8]) -> Result<Uri, String> {
    // (letters beyond ASCII are sent as they are by some servers)
    let to: String = to.iter().map(|b| if b.is_ascii_graphic() { (*b as char).to_string() } else { format!("%{b:02X}") }).collect();
    let to = to.split('#').next().unwrap_or("");
    let scheme = from.scheme_str().unwrap_or("https");
    let authority = from.authority().map(|a| a.as_str().rsplit('@').next().unwrap_or("")).unwrap_or("");
    let whole = if to.find(':').is_some_and(|c| c < to.find(['/', '?']).unwrap_or(to.len())) {
        to.to_string()
    } else if to.starts_with("//") {
        format!("{scheme}:{to}")
    } else if to.starts_with('/') {
        format!("{scheme}://{authority}{to}")
    } else if to.starts_with('?') || to.is_empty() {
        format!("{scheme}://{authority}{}{to}", from.path())
    } else {
        let folder = from.path().rsplit_once('/').map_or("", |(d, _)| d);
        format!("{scheme}://{authority}{folder}/{to}")
    };
    let uri = web_address(&whole).map_err(|e| format!("it was sent on, but {e}"))?;
    // ("." and ".." in the path)
    let (path, query) = (uri.path(), uri.query().map(|q| format!("?{q}")).unwrap_or_default());
    if !path.split('/').any(|p| p == "." || p == "..") {
        return Ok(uri);
    }
    let mut parts: Vec<&str> = vec![];
    for p in path.split('/').skip(1) {
        match p {
            "." => {}
            ".." => {
                parts.pop();
            }
            p => parts.push(p),
        }
    }
    let last = if path.ends_with("/.") || path.ends_with("/..") { "/" } else { "" };
    let path = format!("/{}{last}", parts.join("/")).replace("//", "/");
    web_address(&format!("{}://{}{path}{query}", uri.scheme_str().unwrap_or("https"), uri.authority().map_or("", |a| a.as_str())))
}

/// whether two addresses are the same server (what a plugin sends to one is only for that)
fn same_server(a: &Uri, b: &Uri) -> bool {
    a.scheme_str() == b.scheme_str() && host_of(a) == host_of(b) && port_of(a) == port_of(b)
}

/// the requests under way
#[derive(Default)]
pub struct Requests {
    all: std::collections::HashMap<u64, Request>,
    /// how many files are being written
    files: Arc<(Mutex<usize>, Condvar)>,
}
struct Request {
    plugin: usize,
    stop: Stop,
    to_file: bool,
    progress: Option<Function>,
}
impl Requests {
    pub fn progress(&self, id: u64) -> Option<(usize, Function)> {
        self.all.get(&id).and_then(|r| Some((r.plugin, r.progress.clone()?)))
    }
    pub fn under_way(&self, id: u64) -> bool {
        self.all.contains_key(&id)
    }
    pub fn done(&mut self, id: u64) {
        self.all.remove(&id);
    }
    pub fn stop(&mut self, id: u64) {
        if let Some(r) = self.all.remove(&id) {
            r.stop.stop();
        }
    }
    pub fn stop_plugin(&mut self, plugin: usize) {
        for (_, r) in self.all.extract_if(|_, r| r.plugin == plugin) {
            r.stop.stop();
        }
        LINES.0.lock().unwrap().kept.retain(|(s, _)| s.plugin != plugin);
    }
    /// before mps closes: downloads end here. What's given waits until their half-written files
    /// are gone (a second at most), without holding the plugins' state
    pub fn close(&mut self) -> impl FnOnce() {
        for (_, r) in self.all.extract_if(|_, r| r.to_file) {
            r.stop.stop();
        }
        let files = self.files.clone();
        move || {
            let n = files.0.lock().unwrap();
            let _ = files.1.wait_timeout_while(n, Duration::from_secs(1), |n| *n > 0);
        }
    }
}

/// one file being written: counted until it's dropped
struct Writing(Arc<(Mutex<usize>, Condvar)>);
impl Writing {
    fn new(n: &Arc<(Mutex<usize>, Condvar)>) -> Writing {
        *n.0.lock().unwrap() += 1;
        Writing(n.clone())
    }
}
impl Drop for Writing {
    fn drop(&mut self) {
        *self.0 .0.lock().unwrap() -= 1;
        self.0 .1.notify_all();
    }
}

/// what a kept connection is good for: this plugin's requests to this server, while what's there is still the same
/// (a website, or that device: a yes to one is none to the other)
#[derive(Clone, PartialEq, Eq, Hash)]
struct Server {
    plugin: usize,
    https: bool,
    host: String,
    port: u16,
    device: Option<String>,
    proxied: bool,
}

/// a connection to a server. One request has it at a time, so stopping that one stops no other
struct Line {
    agent: ureq::Agent,
    /// where it connects to, if it has to again
    at: Arc<Mutex<Vec<SocketAddr>>>,
    since: Instant,
}
impl Line {
    fn new(host: &str) -> Line {
        use ureq::tls::{RootCerts, TlsConfig};
        let at = Arc::<Mutex<Vec<SocketAddr>>>::default();
        let c = ureq::Agent::config_builder()
            .http_status_as_error(false)
            // (followed by `run`)
            .max_redirects(0)
            .max_idle_age(KEPT)
            .user_agent(concat!("mps/", env!("CARGO_PKG_VERSION")))
            .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
            .build();
        Line { agent: ureq::Agent::with_parts(c, DefaultConnector::default(), Found { host: host.into(), at: at.clone() }), at, since: Instant::now() }
    }
}

/// the lines nobody uses now, and how many requests each server has
#[derive(Default)]
struct Lines {
    kept: Vec<(Server, Line)>,
    busy: std::collections::HashMap<Server, usize>,
}
impl Lines {
    fn tidy(&mut self) {
        self.kept.retain(|(_, l)| l.since.elapsed() < KEPT);
    }
}
static LINES: LazyLock<(Mutex<Lines>, Condvar)> = LazyLock::new(Default::default);

/// a line while a request uses it
struct Held {
    server: Server,
    line: Option<Line>,
    /// it was used before
    old: bool,
    counts: bool,
    /// its answer was read to the end: the next request may have it
    whole: bool,
}
impl Held {
    /// waits while the server has as many requests as it gets, unless this one doesn't count
    fn take(server: Server, at: Vec<SocketAddr>, counts: bool, stop: &Stop, waited: &mut Duration) -> Result<Held, String> {
        let t = Instant::now();
        let mut l = LINES.0.lock().unwrap();
        while counts && l.busy.get(&server).is_some_and(|n| *n >= AT_ONCE) {
            stop.stopped()?;
            l = LINES.1.wait_timeout(l, Duration::from_millis(100)).unwrap().0;
        }
        *waited += t.elapsed();
        if counts {
            *l.busy.entry(server.clone()).or_default() += 1;
        }
        l.tidy();
        let kept = l.kept.iter().rposition(|(s, _)| *s == server).map(|i| l.kept.swap_remove(i).1);
        drop(l);
        let old = kept.is_some();
        let line = kept.unwrap_or_else(|| Line::new(&server.host));
        *line.at.lock().unwrap() = at;
        Ok(Held { server, line: Some(line), old, counts, whole: false })
    }
    fn line(&self) -> &Line {
        self.line.as_ref().expect("held until it's dropped")
    }
    /// a new one in its place
    fn renew(&mut self) {
        let line = Line::new(&self.server.host);
        line.at.lock().unwrap().clone_from(&self.line().at.lock().unwrap());
        (self.line, self.old) = (Some(line), false);
    }
}
impl Drop for Held {
    fn drop(&mut self) {
        let mut l = LINES.0.lock().unwrap();
        if let (true, Some(mut line)) = (self.whole, self.line.take()) {
            line.since = Instant::now();
            l.kept.push((self.server.clone(), line));
        }
        l.tidy();
        if !self.counts {
            return;
        }
        if let Some(n) = l.busy.get_mut(&self.server) {
            *n -= 1;
            if *n == 0 {
                l.busy.remove(&self.server);
            }
        }
        LINES.1.notify_all();
    }
}

fn why(e: ureq::Error) -> String {
    match e {
        ureq::Error::Timeout(ureq::Timeout::PerRead) => format!("nothing came for {} seconds", PATIENCE.as_secs()),
        ureq::Error::Timeout(ureq::Timeout::Global) => "it took longer than its timeout".into(),
        e => e.to_string(),
    }
}
/// (ureq's errors come wrapped when they're met while reading)
fn why_io(e: std::io::Error) -> String {
    match e.downcast::<ureq::Error>() {
        Ok(e) => why(e),
        Err(e) => e.to_string(),
    }
}

/// takes everything `from` gives to `to`, and tells how far it is
fn pour(from: &mut dyn Read, to: &mut dyn Write, stopped: &AtomicBool, tell: &dyn Fn(u64)) -> Result<u64, String> {
    let mut buf = vec![0; 64 << 10];
    let (mut n, mut told) = (0, Instant::now());
    loop {
        let got = match from.read(&mut buf) {
            Ok(got) => got,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(why_io(e)),
        };
        // (a connection that was shut down can look like the end of it)
        if stopped.load(Ordering::Acquire) {
            return Err("stopped".into());
        }
        if got == 0 {
            tell(n);
            return Ok(n);
        }
        to.write_all(&buf[..got]).map_err(|e| format!("couldn't write the file: {e}"))?;
        n += got as u64;
        if told.elapsed() >= STEP {
            told = Instant::now();
            tell(n);
        }
    }
}

/// `tell`: bytes so far, and of how many if that's known
fn run(ask: Ask, stop: &Stop, may: &May, tell: &dyn Fn(u64, Option<u64>)) -> Result<Reply, String> {
    let proxy = ureq::Proxy::try_from_env();
    let whole = match ask.timeout {
        Some(t) => Some(Duration::from_secs_f64(t)),
        None if ask.to.is_none() => Some(PATIENCE),
        None => None,
    };
    let (start, mut waited) = (Instant::now(), Duration::ZERO);
    // (time spent waiting for the user doesn't count)
    let left = |waited: Duration| match whole.map(|w| w.checked_sub(start.elapsed().saturating_sub(waited)).filter(|d| !d.is_zero())) {
        Some(None) => Err("it took longer than its timeout".to_string()),
        Some(d) => Ok(d),
        None => Ok(None),
    };
    let mut uri = web_address(&ask.url)?;
    let mut method = Method::from_bytes(ask.method.as_bytes()).map_err(|e| e.to_string())?;
    let mut headers = ask.headers.clone();
    let mut body = ask.body.clone().unwrap_or_default();
    let mut hops = 0;
    let (mut res, mut held) = loop {
        let proxied = proxy.as_ref().is_some_and(|p| !p.resolve_target() && !p.is_no_proxy(&uri));
        let (at, device) = allowed(&uri, may, proxied, left(waited)?.unwrap_or(PATIENCE).min(PATIENCE), &mut waited)?;
        stop.stopped()?;
        let https = uri.scheme_str() == Some("https");
        let server = Server { plugin: may.plugin, https, host: host_of(&uri), port: port_of(&uri), device, proxied };
        let mut held = Held::take(server, at, ask.to.is_none(), stop, &mut waited)?;
        let mut res = loop {
            let agent = held.line().agent.clone();
            stop.with(&agent)?;
            let mut req = ureq::http::Request::builder().method(method.clone()).uri(&uri);
            for (k, v) in &headers {
                req = req.header(k, v);
            }
            let mut c = agent.configure_request(req.body(body.clone()).map_err(|e| e.to_string())?).timeout_global(left(waited)?);
            if ask.to.is_some() {
                // (as it is: a file that's packed stays so, and its size is known beforehand)
                c = c.accept_encoding("identity").timeout_resolve(Some(PATIENCE)).timeout_connect(Some(PATIENCE)).timeout_per_read(Some(PATIENCE)).timeout_per_write(Some(PATIENCE));
            }
            match agent.run(c.build()) {
                Ok(r) => break r,
                // (the server may have hung up just as it was asked again)
                Err(e) if held.old && matches!(method, Method::GET | Method::HEAD) && !matches!(e, ureq::Error::Timeout(_)) => {
                    stop.stopped()?;
                    held.renew();
                }
                Err(e) => return Err(why(e)),
            }
        };
        let status = res.status();
        let to = match status {
            StatusCode::MOVED_PERMANENTLY | StatusCode::FOUND | StatusCode::SEE_OTHER | StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT => res.headers().get(header::LOCATION),
            _ => None,
        };
        let Some(to) = to.cloned() else { break (res, held) };
        hops += 1;
        if hops > MOST_HOPS {
            return Err(format!("it was sent on more than {MOST_HOPS} times"));
        }
        let next = onward(&uri, to.as_bytes())?;
        // (what comes with it is short, if there's anything: read, the connection can stay)
        let rest = res.body_mut().with_config().limit(16 << 10).read_to_vec();
        drop(res);
        held.whole = stop.done() && rest.is_ok();
        drop(held);
        // (as browsers do: the answer to what was sent is fetched, unless the server says to send it again)
        let again = matches!(status, StatusCode::TEMPORARY_REDIRECT | StatusCode::PERMANENT_REDIRECT);
        if !again && method != Method::HEAD && (method == Method::POST || status == StatusCode::SEE_OTHER) {
            method = Method::GET;
            body.clear();
            headers.retain(|(k, _)| !k.to_ascii_lowercase().starts_with("content-"));
        }
        if !same_server(&uri, &next) {
            // (keys and logins are in headers, under any name)
            headers.retain(|(k, _)| k.parse::<HeaderName>().is_ok_and(|k| [header::ACCEPT, header::ACCEPT_LANGUAGE, header::USER_AGENT, header::RANGE, header::CONTENT_TYPE].contains(&k)));
        }
        uri = next;
    };
    let status = res.status().as_u16();
    let headers = res.headers().iter().map(|(k, v)| (k.as_str().to_string(), String::from_utf8_lossy(v.as_bytes()).into_owned())).collect();
    let total = if res.headers().contains_key("content-encoding") { None } else { res.body().content_length() };
    let tell = |n| tell(n, total);
    // (an error page, or "not changed", doesn't take the place of the file)
    let body = match ask.to.filter(|_| res.status().is_success() && status != 204) {
        Some((path, shown)) => {
            let mut from = res.body_mut().with_config().limit(u64::MAX).reader();
            let n = files::pour_into(&path, |f| pour(&mut from, f, &stop.stopped, &tell))?;
            Body::File(shown, n)
        }
        None => {
            let mut data = vec![];
            let mut from = res.body_mut().with_config().limit(MOST).reader();
            pour(&mut from, &mut data, &stop.stopped, &tell)?;
            Body::Here(data)
        }
    };
    drop(res);
    held.whole = stop.done();
    Ok(Reply { status, headers, body })
}

/// the content of an address (pictures): errors for statuses other than 2xx
pub fn get(url: &str, timeout: f64, may: &May) -> Result<Vec<u8>, String> {
    let ask = Ask { method: "GET".into(), url: url.into(), timeout: Some(timeout), headers: vec![], body: None, to: None };
    match run(ask, &Stop::default(), may, &|_, _| {})? {
        Reply { status, body: Body::Here(b), .. } if (200..300).contains(&status) => Ok(b),
        Reply { status, .. } => Err(format!("{url}: the server answered {status}")),
    }
}

pub fn table_of(lua: &Lua, r: &Reply) -> mlua::Result<Table> {
    let t = lua.create_table()?;
    t.set("status", r.status)?;
    let h = lua.create_table()?;
    for (k, v) in &r.headers {
        // (one sent several times is one list; cookies have commas in them)
        let v = match h.get::<Option<String>>(k.as_str())? {
            Some(before) => format!("{before}{}{v}", if k == "set-cookie" { "\n" } else { ", " }),
            None => v.clone(),
        };
        h.set(k.as_str(), v)?;
    }
    t.set("headers", h)?;
    match &r.body {
        Body::Here(b) => t.set("body", lua.create_string(b)?)?,
        Body::File(p, n) => {
            t.set("path", lua.create_string(p)?)?;
            t.set("size", *n as f64)?;
        }
    }
    Ok(t)
}

/// shell.http.request(url, function(res, err) end), or with options: { url =, method = "GET",
/// timeout = 30, headers =, body =, to = path, progress = function(e) end }
/// asks the user first (see trust/permission.rs); gives something to cancel it with
pub fn install(lua: &Lua, plugin: usize, st: &St) -> mlua::Result<Table> {
    const WHAT: &str = "send a web request to";
    let http = lua.create_table()?;
    let s = st.clone();
    http.set(
        "request",
        lua.create_function(move |lua, (what, f): (Value, Function)| {
            let err = |m: String| mlua::Error::runtime(format!("http.request: {m}"));
            let opts = match what {
                Value::Table(t) => t,
                Value::String(url) => {
                    let t = lua.create_table()?;
                    t.set("url", url)?;
                    t
                }
                _ => return Err(err("give a URL, or { url = ..., method = ..., ... }".into())),
            };
            for pair in opts.pairs::<String, Value>() {
                let (k, _) = pair?;
                if !["method", "url", "timeout", "headers", "body", "to", "progress"].contains(&k.as_str()) {
                    return Err(err(format!("unknown option \"{k}\" (it takes method, url, timeout, headers, body, to and progress)")));
                }
            }
            let method = opts.get::<Option<String>>("method")?.map_or("GET".to_string(), |m| m.to_ascii_uppercase());
            if !["GET", "POST", "PUT", "PATCH", "DELETE", "HEAD"].contains(&method.as_str()) {
                return Err(err(format!("method \"{method}\" is not GET, POST, PUT, PATCH, DELETE or HEAD")));
            }
            let url: String = opts.get::<Option<String>>("url")?.ok_or_else(|| err("give the url".into()))?;
            web_address(&url).map_err(err)?;
            let timeout = match opts.get::<Value>("timeout")? {
                Value::Integer(i) if i > 0 => Some(i as f64),
                Value::Number(n) if n > 0.0 && n < 1e9 => Some(n),
                Value::Nil => None,
                _ => return Err(err("timeout is a number of seconds above 0".into())),
            };
            let mut headers: Vec<(String, String)> = vec![];
            if let Some(h) = opts.get::<Option<Table>>("headers")? {
                for pair in h.pairs::<String, String>() {
                    let (k, v) = pair?;
                    // (servers that hold many sites go by it: it would reach another than the user allowed)
                    if k.trim().eq_ignore_ascii_case("host") {
                        return Err(err("the Host header is the address's own".into()));
                    }
                    headers.push((k, v));
                }
            }
            let body: Option<Vec<u8>> = opts.get::<Option<mlua::LuaString>>("body")?.map(|b| b.as_bytes().to_vec());
            let to = match opts.get::<Value>("to")? {
                Value::Nil => None,
                Value::String(p) if method != "HEAD" => Some(p.as_bytes().to_vec()),
                Value::String(_) => return Err(err("HEAD has nothing to write to a file (to)".into())),
                _ => return Err(err("to is the path of a file".into())),
            };
            let progress = match opts.get::<Value>("progress")? {
                Value::Nil => None,
                Value::Function(p) => Some(p),
                _ => return Err(err("progress is a function".into())),
            };

            let mut st = s.borrow_mut();
            let id = st.id();
            st.answers.insert(id, (plugin, f));
            let tx = st.to_host.clone();
            let may = may_start(&mut st, plugin, WHAT, &url).and_then(|_| {
                to.map(|given| Ok((files::may_write(&mut st, plugin, &given, false, "download a file to")?, given))).transpose()
            });
            let s2 = s.clone();
            let cancel = crate::host::api::handle(lua, "cancel", move || {
                let mut st = s2.borrow_mut();
                st.answers.remove(&id);
                st.requests.stop(id);
            })?;
            let to = match may {
                Ok(to) => to,
                Err(e) => {
                    let _ = tx.send(Msg::HttpReply { id, result: Err(e) });
                    return Ok(cancel);
                }
            };
            let ask = Ask { method, url, timeout, headers, body, to };
            let stop = Stop::default();
            let writing = ask.to.is_some().then(|| Writing::new(&st.requests.files));
            let tells = progress.is_some();
            let may = May { to_host: tx.clone(), id: Some(id), plugin, what: WHAT };
            st.requests.all.insert(id, Request { plugin, stop: stop.clone(), to_file: ask.to.is_some(), progress });
            drop(st);
            std::thread::Builder::new()
                .name("http".into())
                .spawn(move || {
                    let tell = |done, total| {
                        if tells {
                            let _ = tx.send(Msg::HttpProgress { id, done, total });
                        }
                    };
                    let result = run(ask, &stop, &may, &tell);
                    drop(writing);
                    let _ = tx.send(Msg::HttpReply { id, result });
                })
                .map_err(|e| err(e.to_string()))?;
            Ok(cancel)
        })?,
    )?;
    Ok(http)
}

/// packs, or unpacks (one file after another, as `gzip -d` does)
pub fn gzip(data: &[u8], pack: bool, most: u64) -> Result<Vec<u8>, String> {
    let mut out = vec![];
    if pack {
        flate2::read::GzEncoder::new(data, flate2::Compression::default()).read_to_end(&mut out).map_err(|e| e.to_string())?;
        return Ok(out);
    }
    flate2::read::MultiGzDecoder::new(data).take(most + 1).read_to_end(&mut out).map_err(|e| format!("bad gzip data: {e}"))?;
    if out.len() as u64 > most {
        return Err(format!("unpacked, it's larger than {} MiB", most >> 20));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::path::Path;

    /// a server that sends this, once, and then waits or hangs up
    fn serve(answer: Vec<u8>, hold: bool) -> String {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/x", l.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut c, _) = l.accept().unwrap();
            let _ = c.read(&mut [0; 4096]);
            let _ = c.write_all(&answer);
            if hold {
                std::thread::sleep(Duration::from_secs(5));
            }
        });
        url
    }
    /// the plugins' thread, which says yes to what `yes` does; what it was asked is sent on
    fn host(yes: fn(&Want) -> bool) -> (May, mpsc::Receiver<Want>) {
        let (to_host, rx) = mpsc::channel();
        let (note, asked) = mpsc::channel();
        std::thread::spawn(move || {
            for m in rx {
                if let Msg::HttpMay { want, tell, .. } = m {
                    let _ = tell.send(if yes(&want) { Ok(()) } else { Err("refused".into()) });
                    let _ = note.send(want);
                }
            }
        });
        (May { to_host, id: None, plugin: 0, what: "" }, asked)
    }
    fn ask(url: &str) -> Ask {
        Ask { method: "GET".into(), url: url.into(), timeout: Some(5.0), headers: vec![], body: None, to: None }
    }
    fn fetch(url: String, to: &Path, stop_after: Option<Duration>) -> Result<Reply, String> {
        let ask = Ask { method: "GET".into(), url, timeout: None, headers: vec![], body: None, to: Some((to.to_path_buf(), b"x".to_vec())) };
        let stop = Stop::default();
        if let Some(t) = stop_after {
            let s = stop.clone();
            std::thread::spawn(move || {
                std::thread::sleep(t);
                s.stop();
            });
        }
        run(ask, &stop, &host(|_| true).0, &|_, _| {})
    }
    /// a folder of its own with a file in it that says "old"
    fn old(name: &str) -> PathBuf {
        let d = std::env::temp_dir().join(format!("mps-test-{}-{name}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        std::fs::write(d.join("f"), "old").unwrap();
        d.join("f")
    }
    /// what the file says now; nothing else may be left beside it
    fn now(f: &Path) -> String {
        let d = f.parent().unwrap();
        assert_eq!(std::fs::read_dir(d).unwrap().count(), 1);
        let s = std::fs::read_to_string(f).unwrap();
        std::fs::remove_file(f).unwrap();
        std::fs::remove_dir(d).unwrap();
        s
    }

    #[test]
    fn only_whole_files_arrive() {
        let f = old("whole");
        let r = fetch(serve(b"HTTP/1.1 200 OK\r\nContent-Length: 3\r\n\r\nnew".to_vec(), false), &f, None).unwrap();
        assert!(matches!(r.body, Body::File(_, 3)));
        assert_eq!(now(&f), "new");
        // cut off
        for a in ["Content-Length: 30\r\n\r\nnew", "Transfer-Encoding: chunked\r\n\r\n3\r\nnew\r\n"] {
            let f = old("cut");
            assert!(fetch(serve(format!("HTTP/1.1 200 OK\r\n{a}").into_bytes(), false), &f, None).is_err());
            assert_eq!(now(&f), "old");
        }
        // an error page
        let f = old("404");
        let r = fetch(serve(b"HTTP/1.1 404 No\r\nContent-Length: 4\r\n\r\ngone".to_vec(), false), &f, None).unwrap();
        assert!(r.status == 404 && matches!(r.body, Body::Here(b) if b == b"gone"));
        assert_eq!(now(&f), "old");
    }

    /// a server that answers each request with `answer(its text)`, and tells what it was sent
    fn server(answer: impl Fn(&str) -> String + Send + 'static) -> (u16, mpsc::Receiver<String>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        std::thread::spawn(move || {
            for c in l.incoming() {
                let mut c = c.unwrap();
                let mut b = [0; 4096];
                let n = c.read(&mut b).unwrap_or(0);
                let text = String::from_utf8_lossy(&b[..n]).to_string();
                let _ = c.write_all(answer(&text).as_bytes());
                let _ = tx.send(text);
            }
        });
        (port, rx)
    }
    const OK: &str = "HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok";
    fn moved(status: u16, to: &str) -> String {
        format!("HTTP/1.1 {status} Moved\r\nLocation: {to}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
    }

    #[test]
    fn sent_on_to_another_site_asks() {
        let (port, got) = server(|_| OK.into());
        let (first, _) = server(move |_| moved(302, &format!("http://10.255.255.1:{port}/x")));
        let (may, asked) = host(|w| *w == Want::Device("localhost".into()));
        let r = run(ask(&format!("http://127.0.0.1:{first}/")), &Stop::default(), &may, &|_, _| {});
        assert_eq!(r.err().as_deref(), Some("refused"));
        assert_eq!(asked.recv().unwrap(), Want::Device("localhost".into()));
        assert_eq!(asked.recv().unwrap(), Want::Device("10.255.255.1".into()));
        assert!(got.try_recv().is_err());
        // a site is asked about before its name is looked up
        let (first, _) = server(|_| moved(302, "https://nowhere.invalid/x"));
        let (may, asked) = host(|w| matches!(w, Want::Device(_)));
        assert!(run(ask(&format!("http://127.0.0.1:{first}/")), &Stop::default(), &may, &|_, _| {}).is_err());
        assert_eq!(asked.iter().take(2).last(), Some(Want::Site("nowhere.invalid".into())));
        // and not to anything but the web
        let (first, _) = server(|_| moved(302, "file:///etc/hostname"));
        assert!(run(ask(&format!("http://127.0.0.1:{first}/")), &Stop::default(), &host(|_| true).0, &|_, _| {}).is_err_and(|e| e.contains("it was sent on, but")));
        // round and round
        let (first, _) = server(|_| moved(302, "/again"));
        assert!(run(ask(&format!("http://127.0.0.1:{first}/")), &Stop::default(), &host(|_| true).0, &|_, _| {}).is_err_and(|e| e.contains("more than 10 times")));
    }

    #[test]
    fn keys_stay_with_their_server() {
        let mut a = ask("");
        a.headers = vec![("X-Api-Key".into(), "SECRET".into()), ("Accept".into(), "text/x".into()), ("Content-Type".into(), "text/y".into())];
        (a.method, a.body) = ("POST".into(), Some(b"hello".to_vec()));
        let go = |a: &Ask, status: u16, same: bool| {
            let (port, got) = server(|_| OK.into());
            let (first, sent) = server(move |t| if t.contains(" /x ") { OK.into() } else { moved(status, &if same { "x".into() } else { format!("http://127.0.0.1:{port}/x") }) });
            let a = Ask { method: a.method.clone(), url: format!("http://127.0.0.1:{first}/"), timeout: a.timeout, headers: a.headers.clone(), body: a.body.clone(), to: None };
            assert!(matches!(run(a, &Stop::default(), &host(|_| true).0, &|_, _| {}).unwrap().body, Body::Here(b) if b == b"ok"));
            assert!(sent.recv().unwrap().contains("SECRET"));
            if same { sent.recv().unwrap() } else { got.recv().unwrap() }
        };
        let t = go(&a, 302, false);
        assert!(t.starts_with("GET ") && !t.contains("SECRET") && t.contains("text/x") && !t.contains("text/y") && !t.contains("hello"), "{t}");
        let t = go(&a, 307, false);
        assert!(t.starts_with("POST ") && !t.contains("SECRET") && t.contains("text/y"), "{t}");
        let t = go(&a, 303, true);
        assert!(t.starts_with("GET ") && t.contains("SECRET"), "{t}");
    }

    #[test]
    fn a_name_that_leads_home_is_a_device() {
        let a = |s: &str| s.parse::<SocketAddr>().unwrap();
        assert_eq!(sort_out(vec![a("[fd12::9]:80"), a("10.255.255.1:80")]), (vec![a("10.255.255.1:80")], Some("10.255.255.1".into())));
        // (a site that lists a device too only gets its own)
        assert_eq!(sort_out(vec![a("127.0.0.1:80"), a("203.0.113.5:80")]), (vec![a("203.0.113.5:80")], None));
        assert_eq!(sort_out(vec![a("[::1]:80"), a("127.0.0.1:80")]).1, Some("localhost".into()));
        // "localhost.localdomain"-like names are looked up first, and then asked about as the device they are
        let (port, _) = server(|_| OK.into());
        let (may, asked) = host(|_| true);
        assert!(run(ask(&format!("http://localhost:{port}/")), &Stop::default(), &may, &|_, _| {}).is_ok());
        assert_eq!(asked.try_iter().collect::<Vec<_>>(), [Want::Device("localhost".into())]);
    }

    /// a server that keeps its connections, `answers` on each before it hangs up; tells which one each request came by,
    /// and how many requests it had at once at most
    fn keeping(answers: usize) -> (u16, mpsc::Receiver<usize>, Arc<Mutex<(usize, usize)>>) {
        let l = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = l.local_addr().unwrap().port();
        let (tx, rx) = mpsc::channel();
        let load = Arc::<Mutex<(usize, usize)>>::default();
        let all = load.clone();
        std::thread::spawn(move || {
            for (n, c) in l.incoming().enumerate() {
                let (mut c, tx, all) = (c.unwrap(), tx.clone(), all.clone());
                std::thread::spawn(move || {
                    for _ in 0..answers {
                        let mut b = [0; 4096];
                        if c.read(&mut b).unwrap_or(0) == 0 {
                            return;
                        }
                        let _ = tx.send(n);
                        {
                            let mut a = all.lock().unwrap();
                            a.0 += 1;
                            a.1 = a.1.max(a.0);
                        }
                        std::thread::sleep(Duration::from_millis(20));
                        all.lock().unwrap().0 -= 1;
                        let _ = c.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    }
                });
            }
        });
        (port, rx, load)
    }

    #[test]
    fn connections_are_kept() {
        let (port, by, _) = keeping(3);
        let url = format!("http://127.0.0.1:{port}/");
        let go = |plugin: usize| {
            let (mut may, asked) = host(|_| true);
            may.plugin = plugin;
            assert_eq!(run(ask(&url), &Stop::default(), &may, &|_, _| {}).map(|r| r.status), Ok(200));
            // (every request is asked about, whatever it goes by)
            assert_eq!(asked.recv().unwrap(), Want::Device("localhost".into()));
            by.recv().unwrap()
        };
        // (the server hangs up after three; another plugin gets a line of its own)
        assert_eq!([go(901), go(901), go(902), go(901), go(901)], [0, 0, 1, 0, 2]);
        // refused, it isn't used either
        let (mut may, _asked) = host(|_| false);
        may.plugin = 901;
        assert!(run(ask(&url), &Stop::default(), &may, &|_, _| {}).is_err());
        assert!(by.try_recv().is_err());
        // a plugin that's stopped leaves none behind
        Requests::default().stop_plugin(901);
        assert_eq!(go(901), 3);
        // a request that's stopped after it's done stops nothing
        let stop = Stop::default();
        let (mut may, _asked) = host(|_| true);
        may.plugin = 901;
        assert!(run(ask(&url), &stop, &may, &|_, _| {}).is_ok());
        stop.stop();
        assert_eq!((by.recv().unwrap(), go(901)), (3, 3));
    }

    #[test]
    fn a_few_at_a_time() {
        let (port, by, load) = keeping(99);
        let all: Vec<_> = (0..30)
            .map(|_| {
                std::thread::spawn(move || {
                    let (mut may, _asked) = host(|_| true);
                    may.plugin = 903;
                    run(ask(&format!("http://127.0.0.1:{port}/")), &Stop::default(), &may, &|_, _| {}).map(|r| r.status)
                })
            })
            .collect();
        assert!(all.into_iter().all(|t| t.join().unwrap() == Ok(200)));
        let lines = by.try_iter().max().unwrap() + 1;
        assert!(load.lock().unwrap().1 <= AT_ONCE && lines <= AT_ONCE, "{lines} connections");
    }

    #[test]
    fn where_redirects_lead() {
        let from = web_address("https://user:pw@a.org:8443/one/two?q=1").unwrap();
        for (to, at) in [
            ("https://b.org/x#frag", "https://b.org/x"),
            ("//b.org/x", "https://b.org/x"),
            ("/x?y=/../z", "https://a.org:8443/x?y=/../z"),
            ("x", "https://a.org:8443/one/x"),
            ("../x", "https://a.org:8443/x"),
            ("./", "https://a.org:8443/one/"),
            ("../../../x/.", "https://a.org:8443/x/"),
            ("?p=2", "https://a.org:8443/one/two?p=2"),
            ("/a:b", "https://a.org:8443/a:b"),
        ] {
            assert_eq!(onward(&from, to.as_bytes()).unwrap().to_string(), at, "{to}");
        }
        assert_eq!(onward(&from, "/ä b".as_bytes()).unwrap().to_string(), "https://a.org:8443/%C3%A4%20b");
        for to in ["ftp://b.org/", "file:///etc/passwd", "https:///x", "javascript:1"] {
            assert!(onward(&from, to.as_bytes()).is_err(), "{to}");
        }
    }

    #[test]
    fn stopping_ends_it_at_once() {
        // (without a length, the end of the connection is the end of the file)
        for a in ["Content-Length: 30\r\n\r\nnew", "Connection: close\r\n\r\nnew"] {
            let f = old("stop");
            let t = Instant::now();
            assert!(fetch(serve(format!("HTTP/1.1 200 OK\r\n{a}").into_bytes(), true), &f, Some(Duration::from_millis(200))).is_err());
            assert!(t.elapsed() < Duration::from_secs(2));
            assert_eq!(now(&f), "old");
        }
    }

    #[test]
    fn gzip_there_and_back() {
        let text = "Cowboy Bebop|カウボーイビバップ\n".repeat(1000);
        let packed = gzip(text.as_bytes(), true, 0).unwrap();
        assert!(packed.len() < 500 && packed.starts_with(b"\x1f\x8b"));
        assert_eq!(gzip(&packed, false, 1 << 20).unwrap(), text.as_bytes());
        assert_eq!(gzip(&[packed.clone(), packed.clone()].concat(), false, 1 << 20).unwrap().len(), text.len() * 2);
        assert!(gzip(&packed, false, 100).is_err());
        assert!(gzip(&packed[..packed.len() - 9], false, 1 << 20).is_err());
        assert!(gzip(b"<html>", false, 100).is_err());
    }
}
