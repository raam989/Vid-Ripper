//! "Search in a browser window": the page opens in a separate window of the app, the user starts
//! the video, and the app watches where it comes from. For sites that load the video only with
//! JavaScript, on playback.
//!
//! The foreign page cannot call the app's commands (the capabilities cover only the main window):
//! the data is queried from here with `eval_with_callback`, and nothing in it is accepted without
//! checking.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, mpsc};
use std::time::{Duration, Instant};

use serde::Deserialize;
use tauri::webview::NewWindowResponse;
use tauri::{AppHandle, Manager, Url, WebviewUrl, WebviewWindowBuilder};

use crate::sniff::{self, Candidate, PageScan};
use crate::topframe;
use crate::window::background_mode;
use crate::ytdlp::Running;

pub const LABEL: &str = "finder";
/// the page's process stopped (the interface has a readable text for it: explainError)
const CRASHED: &str = "vr-browser-crashed";
const POLL: Duration = Duration::from_millis(500);
/// how long the bar shows that the app blocked a redirect
const NOTICE: Duration = Duration::from_secs(15);

/// The texts of the window in the app's language (given by the UI). In `found` and `short`, {x} is
/// replaced with the length and resolution.
#[derive(Deserialize, serde::Serialize, Clone)]
pub struct Texts {
    title: String,
    hint: String,
    short: String,
    found: String,
    unsupported: String,
    cancel: String,
    accept: String,
    back: String,
    pick: String,
    unpick: String,
    /// while selecting / after selecting, until a video starts there
    picking: String,
    picked: String,
    /// the page went somewhere else (because of an ad)
    away: String,
    /// a blocked redirect ({x}: where it would have gone), and the button that opens it anyway
    blocked: String,
    open: String,
}

/// A signal from the page: a started video ("video") or a requested media file ("file").
#[derive(Deserialize, Debug, Clone, Default)]
struct Item {
    #[serde(default)]
    kind: String,
    #[serde(default)]
    url: String,
    #[serde(default)]
    frame: String,
    /// which element of the main page it is in (for selecting)
    #[serde(default)]
    host: String,
    /// on which page, and in which load of it, the signal came (filled in by us)
    #[serde(skip)]
    page: String,
    #[serde(skip)]
    doc: String,
    duration: Option<f64>,
    height: Option<i64>,
}

#[derive(Deserialize)]
struct Poll {
    items: Vec<Item>,
    action: Option<String>,
    /// the elements of the videos in the selected place (None: nothing selected)
    picked: Option<Vec<String>>,
    head: Option<String>,
    title: String,
    page: String,
    /// the id of this load of the page (new after a reload, unchanged when only the address
    /// changes)
    #[serde(default)]
    doc: String,
    ua: String,
}

/// What the user chose in the window.
#[derive(Default)]
pub struct Found {
    /// the most likely one first; if `clear`, only the first counts
    pub candidates: Vec<Candidate>,
    pub clear: bool,
    pub title: String,
    pub image: String,
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Text safe for a header: no control characters, reasonable length.
fn header_safe(text: &str) -> String {
    text.chars().filter(|c| !c.is_control()).take(2000).collect()
}

/// The possible videos from the signals. The link of a video served in pieces (blob:) is the
/// playlist requested before it by the frame (the first is the master list, the rest belong to the
/// qualities). The second value: was there a video whose link cannot be determined. With a
/// selection (`picked`) only the videos played there count.
fn candidates(items: &[Item], scan: &PageScan, ua: &str, picked: Option<&[String]>) -> (Vec<Candidate>, bool) {
    let mut out: Vec<Candidate> = Vec::new();
    let mut wanted: Vec<String> = Vec::new();
    let mut blobs: Vec<(&str, Option<String>)> = Vec::new();
    let mut lists: Vec<(&str, &str)> = Vec::new(); // (frame, playlist), not used yet
    for it in items {
        if it.kind == "file" {
            let path = it.url.split(['?', '#']).next().unwrap_or("").to_lowercase();
            if is_http(&it.url) && (path.contains(".m3u8") || path.contains(".mpd")) {
                lists.push((&it.frame, &it.url));
            }
            continue;
        }
        let url = if is_http(&it.url) {
            it.url.clone()
        } else if it.url.starts_with("blob:") {
            let known = blobs.iter().position(|(b, u)| *b == it.url && u.is_some());
            match known {
                Some(i) => blobs[i].1.clone().unwrap(),
                None => {
                    let list = lists.iter().find(|(f, _)| *f == it.frame).map(|(_, u)| u.to_string());
                    lists.retain(|(f, _)| *f != it.frame);
                    blobs.retain(|(b, _)| *b != it.url);
                    blobs.push((&it.url, list.clone()));
                    let Some(list) = list else { continue };
                    list
                }
            }
        } else {
            continue;
        };
        if sniff::is_ad_url(&url) {
            continue;
        }
        if picked.is_none_or(|p| p.contains(&it.host)) {
            wanted.push(url.clone());
        }
        let duration = it.duration.filter(|d| d.is_finite() && *d > 0.0);
        let height = it.height.filter(|h| *h > 0);
        if let Some(c) = out.iter_mut().find(|c| c.url == url) {
            c.duration = duration.or(c.duration);
            c.height = height.max(c.height);
            continue;
        }
        let mut c = Candidate::new(url, serde_json::json!({}), scan, false);
        c.duration = duration;
        c.height = height;
        c.referer = header_safe(if is_http(&it.frame) { &it.frame } else { "" });
        c.user_agent = header_safe(ua);
        out.push(c);
    }
    out.retain(|c| wanted.contains(&c.url));
    (out, blobs.iter().any(|(_, u)| u.is_none()))
}

/// The videos seen on the page of the video (`page`, `doc`). Pages of the same site opened earlier
/// do not count: another video was playing there. If the address changed during playback without a
/// reload, every signal of this load of the page is needed.
fn on_page(items: &[Item], page: &str, doc: &str, scan: &PageScan, ua: &str, picked: Option<&[String]>) -> (Vec<Candidate>, bool) {
    let bare = |u: &str| u.split('#').next().unwrap_or("").to_string();
    let only = |keep: &dyn Fn(&Item) -> bool| items.iter().filter(|i| keep(i)).cloned().collect::<Vec<_>>();
    let page = bare(page);
    let found = candidates(&only(&|i| bare(&i.page) == page), scan, ua, picked);
    if found.0.is_empty() { candidates(&only(&|i| i.doc == doc), scan, ua, picked) } else { found }
}

/// "16:48 · 1080p"
fn describe(c: &Candidate) -> String {
    let mut parts = Vec::new();
    if let Some(d) = c.duration {
        let s = d.round() as u64;
        parts.push(if s >= 3600 { format!("{}:{:02}:{:02}", s / 3600, s / 60 % 60, s % 60) } else { format!("{}:{:02}", s / 60, s % 60) });
    }
    if let Some(h) = c.height {
        parts.push(format!("{h}p"));
    }
    parts.join(" · ")
}

/// The text of the bar, and whether a video can be chosen already.
fn bar_text(best: Option<&Candidate>, page_duration: Option<f64>, lost: bool, t: &Texts) -> (String, bool) {
    match best {
        // with unknown length and resolution the colon should not stay there either
        Some(c) if c.is_main(page_duration) || c.duration.is_none_or(|d| d >= 60.0) => {
            (t.found.replace("{x}", &describe(c)).trim_end_matches([' ', ':']).to_string(), true)
        }
        Some(c) => (t.short.replace("{x}", &describe(c)), true),
        None if lost => (t.unsupported.clone(), false),
        None => (t.hint.clone(), false),
    }
}

/// Is it the same site ("www." and subdomains do not matter).
fn same_site(a: &str, b: &str) -> bool {
    let host = |u: &str| u.parse::<Url>().ok().and_then(|u| u.host_str().map(|h| h.trim_start_matches("www.").to_string()));
    let (Some(a), Some(b)) = (host(a), host(b)) else { return false };
    a == b || a.ends_with(&format!(".{b}")) || b.ends_with(&format!(".{a}"))
}

/// Where "Back" goes. It does not follow the browser history, because a redirecting page would take
/// the user away again: it goes to the last seen other page of the video's site, or from a foreign
/// site to the latest own page. `pages`: the opened pages in order, the last one is the current.
fn back_target(pages: &[String]) -> Option<&str> {
    let (home, now) = (pages.first()?, pages.last()?);
    pages.iter().rev().find(|p| *p != now && same_site(p, home)).map(String::as_str)
}

/// May the window go here: a web page, or the page's own inner frame. Links that open other apps
/// and the app's internal addresses are not allowed.
fn allowed(url: &Url) -> bool {
    matches!(url.scheme(), "http" | "https" | "about" | "data" | "blob")
}

/// Against redirecting ads: once the page of the video has appeared, the window cannot go to a
/// foreign site (embedded frames can). The user can allow it in the bar.
#[derive(Default)]
struct Guard {
    /// the page of the video; until it appears, the link may redirect freely
    home: Option<String>,
    /// what the user opened
    opened: Vec<String>,
    /// opening the blocked page right now (it may redirect too): the way is free until then
    opening: Option<Instant>,
    blocked: Option<(String, Instant)>,
}

impl Guard {
    fn knows(&self, url: &str) -> bool {
        self.home.iter().chain(&self.opened).any(|p| same_site(p, url))
    }

    /// Is it forbidden to go here. Remembers what it blocks.
    fn blocks(&mut self, url: &str) -> bool {
        let opening = self.opening.is_some_and(|t| t.elapsed() < NOTICE);
        if self.home.is_none() || opening || !is_http(url) || self.knows(url) {
            return false;
        }
        self.blocked = Some((url.to_string(), Instant::now()));
        true
    }

    /// A new page appeared in the window.
    fn arrived(&mut self, page: &str) {
        if self.home.is_none() {
            self.home = Some(page.to_string());
        } else if self.opening.is_some() && !self.knows(page) {
            self.opened.push(page.to_string());
            self.opening = None;
        }
        self.blocked = None;
    }

    /// The blocked page, while the bar shows it.
    fn notice(&self) -> Option<&str> {
        self.blocked.as_ref().filter(|(_, t)| t.elapsed() < NOTICE).map(|(u, _)| u.as_str())
    }
}

/// Opens the window and waits for the choice. Ok(None): the user closed it, or the search was
/// cancelled. Must be called on a background thread.
pub fn find(app: &AppHandle, running: &Running, id: &str, link: &str, texts: &Texts) -> Result<Option<Found>, String> {
    // yt-dlp accepts a link entered without "https://" too
    let full = if link.contains("://") { link.to_string() } else { format!("https://{link}") };
    let url: Url = full.parse().map_err(|_| "unsupported url".to_string())?;
    if !matches!(url.scheme(), "http" | "https") {
        return Err("unsupported url".into());
    }
    close(app);
    // closing runs on the UI thread: while the previous window exists, no new one can open by this
    // name
    let start = Instant::now();
    while app.get_webview_window(LABEL).is_some() && start.elapsed() < Duration::from_secs(3) {
        std::thread::sleep(Duration::from_millis(20));
    }
    let script = include_str!("browser.js").replace("__TEXTS__", &serde_json::to_string(texts).map_err(|e| e.to_string())?);
    let guard = Arc::new(Mutex::new(Guard::default()));
    let (on_nav, on_load) = (guard.clone(), guard.clone());
    #[allow(unused_mut)]
    let mut builder = WebviewWindowBuilder::new(app, LABEL, WebviewUrl::External(url.clone()))
        .title(format!("{}: {}", texts.title, url.host_str().unwrap_or("")))
        .inner_size(1000.0, 720.0)
        .center()
        .visible(!background_mode())
        .focused(!background_mode())
        // starts clean, leaves no cookies or history behind
        .incognito(true)
        .initialization_script_for_all_frames(script)
        .on_navigation(move |u| allowed(u) && !(topframe::is_top() && on_nav.lock().unwrap().blocks(u.as_str())))
        // popup (ad) windows and downloads are blocked
        .on_new_window(|_, _| NewWindowResponse::Deny)
        .on_download(|_, _| false);
    // the Mac web view does not call itself Safari, and several sites reject that
    #[cfg(target_os = "macos")]
    {
        builder = builder.user_agent(sniff::USER_AGENT);
    }
    let win = builder.build().map_err(|e| e.to_string())?;
    topframe::watch(&win, move |u| on_load.lock().unwrap().blocks(u));
    let crashed = Arc::new(AtomicBool::new(false));
    let on_crash = crashed.clone();
    topframe::on_crash(&win, move || on_crash.store(true, Ordering::Relaxed));

    let (tx, rx) = mpsc::channel::<String>();
    let mut items: Vec<Item> = Vec::new();
    // the data and title of the current page, and separately those of the video's page (if a
    // foreign page came meanwhile)
    let (mut scan, mut home_scan) = (PageScan::default(), PageScan::default());
    let (mut title, mut home_title) = (String::new(), String::new());
    let (mut doc, mut home_page, mut home_doc) = (String::new(), String::new(), String::new());
    let mut shown = String::new();
    let mut pages: Vec<String> = Vec::new();
    let mut picked: Option<Vec<String>> = None;
    loop {
        if running.is_cancelled(id) {
            let _ = win.destroy();
            return Ok(None);
        }
        if crashed.load(Ordering::Relaxed) {
            let _ = win.destroy();
            return Err(CRASHED.into());
        }
        // the window was closed (or the app is quitting)
        if app.get_webview_window(LABEL).is_none() {
            return Ok(None);
        }
        let tx = tx.clone();
        let _ = win.eval_with_callback("window.__vr ? window.__vr.poll() : null", move |r| {
            let _ = tx.send(r);
        });
        std::thread::sleep(POLL);
        let mut ua = String::new();
        let mut action = None;
        for raw in rx.try_iter() {
            // the answer is a text wrapped in JSON, with our own JSON inside
            let Some(p) = serde_json::from_str::<String>(&raw).ok().and_then(|s| serde_json::from_str::<Poll>(&s).ok()) else { continue };
            if items.len() < 3000 {
                items.extend(p.items.into_iter().map(|i| Item { page: p.page.clone(), doc: p.doc.clone(), ..i }));
            }
            if is_http(&p.page) && pages.last() != Some(&p.page) {
                pages.push(p.page.clone());
                guard.lock().unwrap().arrived(&p.page);
                shown.clear(); // new page: the bar must be written again
            }
            if doc != p.doc {
                doc = p.doc.clone();
                shown.clear(); // the same page reloaded: its bar starts empty
            }
            picked = p.picked;
            if let Some(head) = p.head {
                scan = sniff::scan_page(|_, _| Some(head.clone()), &p.page, 1);
            }
            title = p.title;
            if pages.first().is_none_or(|h| same_site(&p.page, h)) {
                (home_scan, home_title) = (scan.clone(), title.clone());
                (home_page, home_doc) = (p.page, p.doc);
            }
            ua = p.ua;
            action = p.action.or(action);
        }
        if ua.is_empty() {
            continue; // no answer yet (the page is just loading)
        }
        // if an ad took the user elsewhere, what was seen on the video's page counts; the foreign
        // page counts only if there was nothing there (the link itself may redirect)
        let away = pages.last().zip(pages.first()).is_some_and(|(now, home)| !same_site(now, home));
        // what the user opened is not an ad
        let known = pages.last().is_some_and(|now| guard.lock().unwrap().knows(now));
        let (mut cands, mut lost) = on_page(&items, &home_page, &home_doc, &home_scan, &ua, if away { None } else { picked.as_deref() });
        let foreign = away && cands.is_empty();
        if foreign {
            let now = pages.last().map_or("", String::as_str);
            (cands, lost) = on_page(&items, now, &doc, &scan, &ua, picked.as_deref());
        }
        let (scan, title) = if foreign { (&scan, &title) } else { (&home_scan, &home_title) };
        let (order, clear) = sniff::decide(&cands, scan.duration);
        match action.as_deref() {
            Some("cancel") => {
                let _ = win.destroy();
                return Ok(None);
            }
            Some("back") => {
                let Some(target) = back_target(&pages).map(String::from) else { continue };
                // the videos of the foreign page are not needed
                items.retain(|i| same_site(&i.page, &target));
                guard.lock().unwrap().opened.clear();
                // the current page leaves the history, so the next "Back" does not lead here
                pages.pop();
                while pages.last().is_some_and(|p| *p != target) {
                    pages.pop();
                }
                if let Ok(u) = target.parse() {
                    let _ = win.navigate(u);
                }
                continue;
            }
            Some("open") => {
                let target = {
                    let mut g = guard.lock().unwrap();
                    g.opening = Some(Instant::now());
                    g.blocked.take().and_then(|(u, _)| u.parse().ok())
                };
                if let Some(u) = target {
                    let _ = win.navigate(u);
                }
                continue;
            }
            Some("ok") if !order.is_empty() => {
                let _ = win.destroy();
                let take = if clear { 1 } else { order.len() };
                let candidates = order[..take].iter().map(|i| std::mem::take(&mut cands[*i])).collect();
                let title = if scan.title.is_empty() { title } else { &scan.title }.clone();
                return Ok(Some(Found { candidates, clear, title, image: scan.image.clone() }));
            }
            _ => {}
        }
        let best = order.first().map(|i| &cands[*i]);
        // the blocked redirect, until the video is found
        let blocked = guard.lock().unwrap().notice().filter(|_| best.is_none()).and_then(|u| Some(u.parse::<Url>().ok()?.host_str()?.to_string()));
        let (text, ready) = match best {
            _ if blocked.is_some() => (texts.blocked.replace("{x}", blocked.as_deref().unwrap_or("")), false),
            _ if foreign && !known => (texts.away.clone(), best.is_some()),
            None if picked.is_some() && !lost => (texts.picked.clone(), false),
            _ => bar_text(best, scan.duration, lost, texts),
        };
        let back = back_target(&pages).is_some();
        // it must be written after a new page loads too, so the title is part of the key
        let key = format!("{text}|{ready}|{back}|{title}");
        if key != shown {
            let arg = serde_json::to_string(&text).unwrap_or_default();
            let _ = win.eval(format!("window.__vr && window.__vr.show({arg}, {ready}, {back}, {})", blocked.is_some()));
            shown = key;
        }
    }
}

/// Closes the window if it is open.
pub fn close(app: &AppHandle) {
    if let Some(win) = app.get_webview_window(LABEL) {
        let _ = win.destroy();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn item(kind: &str, url: &str, frame: &str, duration: Option<f64>, height: Option<i64>) -> Item {
        Item { kind: kind.into(), url: url.into(), frame: frame.into(), duration, height, ..Default::default() }
    }

    #[test]
    fn jelzesekbol_videok() {
        let scan = PageScan { duration: Some(1008.0), ..Default::default() };
        let items = [
            item("video", "https://cdn.r/spot.mp4", "https://a.hu/", Some(20.0), Some(720)),
            item("video", "https://v.exosrv.com/x.mp4", "https://a.hu/", Some(900.0), Some(720)),
            item("video", "https://c.hu/?id=1", "https://p.hu/iframe", None, None),
            item("video", "https://c.hu/?id=1", "https://p.hu/iframe", Some(1008.04), Some(720)),
            item("video", "javascript:x", "https://a.hu/", Some(5.0), None),
        ];
        let (c, lost) = candidates(&items, &scan, "UA\r\nX: 1", None);
        assert_eq!((c.len(), lost), (2, false));
        assert_eq!((c[1].duration, c[1].height, c[1].referer.as_str(), c[1].user_agent.as_str()), (Some(1008.04), Some(720), "https://p.hu/iframe", "UAX: 1"));
        assert_eq!(sniff::decide(&c, scan.duration), (vec![1, 0], true));
        assert_eq!(describe(&c[1]), "16:48 · 720p");
    }

    #[test]
    fn darabokban_adott_video() {
        let scan = PageScan::default();
        let f = "https://p.hu/";
        let items = [
            item("file", "https://c.hu/reklam.m3u8", f, None, None),
            item("video", "blob:https://p.hu/1", f, Some(15.0), Some(720)),
            item("file", "https://c.hu/master.m3u8?t=1", f, None, None),
            item("file", "https://c.hu/1080/index.m3u8", f, None, None),
            item("file", "https://c.hu/seg1.mp4", f, None, None),
            item("video", "blob:https://p.hu/2", f, Some(700.0), Some(1080)),
            item("video", "blob:https://p.hu/2", f, Some(700.0), Some(1080)),
        ];
        let (c, lost) = candidates(&items, &scan, "UA", None);
        assert_eq!(c.iter().map(|c| c.url.as_str()).collect::<Vec<_>>(), ["https://c.hu/reklam.m3u8", "https://c.hu/master.m3u8?t=1"]);
        assert!(!lost);
        // without a playlist its source cannot be determined
        assert_eq!(candidates(&items[1..2], &scan, "UA", None).0.len(), 0);
        assert!(candidates(&items[1..2], &scan, "UA", None).1);
    }

    #[test]
    fn kijelolt_video() {
        let at = |url: &str, d: f64, host: &str| Item { host: host.into(), ..item("video", url, "https://a.hu/", Some(d), Some(720)) };
        let items = [at("https://c.hu/hosszu.mp4", 900.0, "x-0"), at("https://c.hu/kell.mp4", 300.0, "x-1")];
        let urls = |p: Option<&[String]>| candidates(&items, &PageScan::default(), "UA", p).0.into_iter().map(|c| c.url).collect::<Vec<_>>();
        assert_eq!(urls(None).len(), 2);
        assert_eq!(urls(Some(&["x-1".to_string()])), ["https://c.hu/kell.mp4"]);
        assert!(urls(Some(&[])).is_empty());
    }

    #[test]
    fn csak_a_mostani_oldal_videoi() {
        let at = |page: &str, doc: &str, kind: &str, url: &str, d: f64| Item { page: page.into(), doc: doc.into(), ..item(kind, url, "https://a.hu/", Some(d), Some(720)) };
        let items = [
            at("https://a.hu/1", "d1", "video", "https://c.hu/regi.mp4", 5000.0),
            at("https://a.hu/2", "d2", "file", "https://c.hu/uj.m3u8", 0.0),
            at("https://a.hu/2?lejatszas", "d2", "video", "blob:https://a.hu/x", 900.0),
        ];
        let urls = |n: usize, page: &str, doc: &str| on_page(&items[..n], page, doc, &PageScan::default(), "UA", None).0.into_iter().map(|c| c.url).collect::<Vec<_>>();
        assert_eq!(urls(1, "https://a.hu/1#x", "d9"), ["https://c.hu/regi.mp4"]); // the same after a reload too
        assert!(urls(2, "https://a.hu/2", "d2").is_empty()); // the page of another video: the old one is not needed
        // the address changed on playback: the playlist came at the old address
        assert_eq!(urls(3, "https://a.hu/2?lejatszas", "d2"), ["https://c.hu/uj.m3u8"]);
    }

    #[test]
    fn vissza_gomb() {
        let back = |p: &[&str]| back_target(&p.iter().map(|s| s.to_string()).collect::<Vec<_>>()).map(String::from);
        assert_eq!(back(&["https://a.hu/v"]), None);
        // an ad took the user away (with several redirects): back to the page of the video
        assert_eq!(back(&["https://a.hu/v", "https://r.com/1", "https://r2.com/2"]).as_deref(), Some("https://a.hu/v"));
        assert_eq!(back(&["https://a.hu/v", "https://www.a.hu/v2"]).as_deref(), Some("https://a.hu/v"));
        assert_eq!(back(&["https://a.hu/v", "https://r.com/1", "https://a.hu/v"]), None);
        assert!(same_site("https://m.a.hu/x", "https://a.hu/") && !same_site("https://nema.hu/", "https://a.hu/"));
    }

    #[test]
    fn atiranyitas_tiltasa() {
        let mut g = Guard::default();
        // until the page of the video appears, the link may redirect
        assert!(!g.blocks("https://rovidito.com/x"));
        g.arrived("https://a.hu/v");
        assert!(!g.blocks("https://www.a.hu/v2") && !g.blocks("about:blank") && g.notice().is_none());
        assert!(g.blocks("https://reklam.com/1"));
        assert_eq!(g.notice(), Some("https://reklam.com/1"));
        // the user opens it: that page (and where it leads) is free, others are still blocked
        g.opening = Some(Instant::now());
        assert!(!g.blocks("https://kozbenso.com/"));
        g.arrived("https://video.com/1");
        assert!(g.notice().is_none() && !g.blocks("https://video.com/2") && !g.blocks("https://a.hu/v"));
        assert!(g.blocks("https://kozbenso.com/"));
    }

    #[test]
    fn sav_szovege() {
        let w = |s: &str| s.to_string();
        let t = Texts { title: w(""), hint: w("indítsd"), short: w("rövid {x}"), found: w("megvan {x}"), unsupported: w("nem megy"), cancel: w(""), accept: w(""), back: w(""), pick: w(""), unpick: w(""), picking: w(""), picked: w(""), away: w(""), blocked: w(""), open: w("") };
        let bar = |d: f64, page: Option<f64>| {
            let (c, _) = candidates(&[item("video", "https://c.hu/v.mp4", "https://a.hu/", Some(d), Some(720))], &PageScan::default(), "UA", None);
            bar_text(c.first(), page, false, &t).0
        };
        // an ad alone is not "found", not even when the page gives the length of the main video
        assert_eq!(bar(30.0, None), "rövid 0:30 · 720p");
        assert_eq!(bar(30.0, Some(1008.0)), "rövid 0:30 · 720p");
        assert_eq!(bar(30.0, Some(31.0)), "megvan 0:30 · 720p");
        assert_eq!(bar(700.0, None), "megvan 11:40 · 720p");
        assert_eq!(bar_text(None, None, true, &t), (w("nem megy"), false));
        assert_eq!(bar_text(None, None, false, &t), (w("indítsd"), false));
    }

    #[test]
    fn engedett_cimek() {
        let ok = |u: &str| allowed(&u.parse().unwrap());
        assert!(ok("https://a.hu/") && ok("about:blank") && ok("blob:https://a.hu/1"));
        assert!(!ok("tauri://localhost/") && !ok("file:///etc/passwd") && !ok("itms-apps://x") && !ok("asset://localhost/x"));
    }
}
