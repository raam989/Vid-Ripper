//! Finds the main video on sites yt-dlp does not know.
//!
//! Looks for video links in the page's code (and in the embedded players), filters out ads and
//! ranks the rest: first the one the page itself calls its main video (JSON-LD, og:video), then the
//! longer ones. If it is still not clear, the user chooses. Videos loaded later with JavaScript are
//! not visible to this method.

use std::collections::{BTreeSet, VecDeque};
use std::sync::LazyLock;
use std::time::Duration;

use regex::Regex;
use serde_json::Value;

use crate::media::{num, s, video_heights};
use crate::system::{output_with_timeout, quiet_command};
use crate::tools;

pub const USER_AGENT: &str = "Mozilla/5.0 (Macintosh; Intel Mac OS X 10_15_7) AppleWebKit/605.1.15 (KHTML, like Gecko) Version/18.0 Safari/605.1.15";

/// A video shorter than this is suspicious (most ads are 6-45 s).
const SHORT: f64 = 60.0;
/// A yt-dlp result longer than this is accepted without further search.
const LONG_ENOUGH: f64 = 120.0;
/// At most this many videos are offered to choose from.
const MAX_CHOICES: usize = 6;
/// This many videos are measured at a time (a page may have even a hundred).
const MEASURE_AT_ONCE: usize = 8;
const NET_LIMIT: Duration = Duration::from_secs(15);

static MEDIA_RE: LazyLock<Regex> = LazyLock::new(|| {
    // a slash may come after the extension before the query (x.mp4/?token=...), and the file can be
    // a "folder" too (x.mp4/index.m3u8): without the token the server does not send the video
    Regex::new(r#"(?i)https?://[^"'\s<>\\]+?\.(?:m3u8|mp4)(?:/[^"'\s<>\\?,)]*\.(?:m3u8|mp4))?/?(?:\?[^"'\s<>\\]*)?"#).unwrap()
});
static MEDIA_PATH_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)\.(?:m3u8|mp4)/?$").unwrap());
static DIRECT_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?i)\.(?:m3u8|mpd|mp4|m4v|mov|webm|mkv|avi|flv|ts|ogv|mp3|m4a|ogg|opus|wav|flac)$").unwrap());
static IFRAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<iframe[^>]+?src=["']([^"']+)["']"#).unwrap());
static VIDEO_SRC_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)<(?:video|source)\b[^>]*?\ssrc=["']([^"']+)["']"#).unwrap());
static JSON_LD_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r"(?is)<script[^>]*application/ld\+json[^>]*>(.*?)</script>").unwrap());
static META_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?i)<meta\b[^>]*>").unwrap());
static META_NAME_RE: LazyLock<Regex> =
    LazyLock::new(|| Regex::new(r#"(?i)\s(?:property|name|itemprop)=["']([^"']+)["']"#).unwrap());
static META_CONTENT_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?i)\scontent=(?:"([^"]*)"|'([^']*)')"#).unwrap());
static TITLE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?is)<title[^>]*>(.*?)</title>").unwrap());
static NUMBERED_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?s)^(.*\S) \(\d+\)$").unwrap());
static CHAR_CODE_RE: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"&#(?:[xX]([0-9a-fA-F]{1,6})|([0-9]{1,7}));").unwrap());
static ISO_DURATION_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)^P(?:(\d+)D)?(?:T(?:(\d+)H)?(?:(\d+)M)?(?:(\d+(?:\.\d+)?)S)?)?$").unwrap()
});

/// Previews and sample clips: they go to the end of the list.
const JUNK_WORDS: [&str; 7] = ["preview", "trailer", "thumb", "sample", "teaser", "poster", "sprite"];
/// A word in the path of the link that suggests an ad (only as a separate word: not "loads" or
/// "adam").
static AD_WORD_RE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?i)(?:^|[./_-])(?:ads?|adserver|advert\w*|pre-?rolls?|mid-?rolls?|vast|banners?)(?:[./_-]|$)").unwrap()
});
/// Known ad servers (with their subdomains): a video from here is never the main video.
const AD_HOSTS: [&str; 50] = [
    "doubleclick.net", "googlesyndication.com", "googleadservices.com", "imasdk.googleapis.com", "2mdn.net",
    "adnxs.com", "adsrvr.org", "amazon-adsystem.com", "exoclick.com", "exosrv.com",
    "exdynsrv.com", "realsrv.com", "magsrv.com", "trafficjunky.net", "trafficjunky.com",
    "adtng.com", "juicyads.com", "trafficstars.com", "tsyndicate.com", "propellerads.com",
    "popads.net", "popcash.net", "adsterra.com", "hilltopads.net", "hilltopads.com",
    "clickadu.com", "adskeeper.com", "mgid.com", "taboola.com", "outbrain.com",
    "criteo.com", "criteo.net", "smartadserver.com", "adform.net", "teads.tv",
    "springserve.com", "spotxchange.com", "spotx.tv", "fwmrm.net", "innovid.com",
    "flashtalking.com", "moatads.com", "serving-sys.com", "adocean.pl", "gemius.pl",
    "rubiconproject.com", "pubmatic.com", "openx.net", "unrulymedia.com", "vidoomy.com",
];

// ---------- links ----------

fn without_query(url: &str) -> &str {
    url.split(['?', '#']).next().unwrap_or(url)
}

fn host(url: &str) -> String {
    let rest = url.split_once("://").map_or(url, |(_, r)| r);
    let host = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host = host.rsplit('@').next().unwrap_or(host);
    host.split(':').next().unwrap_or(host).to_lowercase()
}

/// Is it the link of a known ad server.
pub fn is_ad_url(url: &str) -> bool {
    let h = host(url);
    AD_HOSTS.iter().any(|a| h.strip_suffix(a).is_some_and(|rest| rest.is_empty() || rest.ends_with('.')))
}

/// A preview, sample clip or a link that looks like an ad (not certain, so it is only ranked
/// lower).
fn is_junk(url: &str) -> bool {
    let low = url.to_lowercase();
    JUNK_WORDS.iter().any(|w| low.contains(w)) || AD_WORD_RE.is_match(without_query(url).split_once("://").map_or("", |(_, r)| r))
}

/// Is it the same file (often only an expiring id differs in the query).
pub fn same_file(a: &str, b: &str) -> bool {
    without_query(a).trim_end_matches('/') == without_query(b).trim_end_matches('/')
}

/// "cdn.site.com / film_720.mp4": this tells the videos apart in the picker dialog.
pub fn short_name(url: &str) -> String {
    let file = without_query(url).trim_end_matches('/').rsplit('/').next().unwrap_or("");
    format!("{} / {}", host(url), file)
}

/// Resolve a relative link against the page URL (a simple urljoin).
fn join_url(base: &str, href: &str) -> Option<String> {
    if href.starts_with("http://") || href.starts_with("https://") {
        return Some(href.to_string());
    }
    let scheme_end = base.find("://")? + 3;
    let scheme = &base[..scheme_end - 3];
    if let Some(rest) = href.strip_prefix("//") {
        return Some(format!("{scheme}://{rest}"));
    }
    let host_end = base[scheme_end..].find('/').map_or(base.len(), |i| scheme_end + i);
    if href.starts_with('/') {
        return Some(format!("{}{href}", &base[..host_end]));
    }
    let path = &base[..base.rfind('/').filter(|i| *i >= host_end).unwrap_or(base.len())];
    Some(format!("{path}/{href}"))
}

// ---------- scanning the page ----------

/// What the page's code reveals about its videos.
#[derive(Default, Debug, Clone)]
pub struct PageScan {
    /// the video links found, the most promising first (without ad servers)
    pub urls: Vec<String>,
    /// the ones the page calls its own main video
    pub main_urls: Vec<String>,
    /// the length of the main video according to the page
    pub duration: Option<f64>,
    /// the title of the page (og:title or <title>), if yt-dlp gave none
    pub title: String,
    /// the page's picture for the video (og:image)
    pub image: String,
}

/// The title of the page, with the common HTML codes decoded.
fn page_title(text: &str) -> String {
    let title = meta_value(text, "og:title").filter(|t| !t.trim().is_empty()).or_else(|| TITLE_RE.captures(text).map(|c| c[1].to_string())).unwrap_or_default();
    let title = [("&quot;", "\""), ("&#039;", "'"), ("&#39;", "'"), ("&apos;", "'"), ("&lt;", "<"), ("&gt;", ">"), ("&nbsp;", " ")]
        .iter()
        .fold(title, |t, (code, ch)| t.replace(code, ch));
    // characters given by number (WordPress writes the dash like this too: &#8211;)
    let title = CHAR_CODE_RE.replace_all(&title, |c: &regex::Captures| {
        let code = c.get(1).map_or_else(|| c[2].parse().ok(), |h| u32::from_str_radix(h.as_str(), 16).ok());
        code.and_then(char::from_u32).map_or_else(|| c[0].to_string(), String::from)
    });
    title.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// The value of a <meta> tag by its name.
fn meta_value(text: &str, key: &str) -> Option<String> {
    META_RE.find_iter(text).find_map(|tag| {
        let name = META_NAME_RE.captures(tag.as_str())?;
        name[1].eq_ignore_ascii_case(key).then(|| meta_content(tag.as_str())).flatten()
    })
}

fn meta_content(tag: &str) -> Option<String> {
    let c = META_CONTENT_RE.captures(tag)?;
    c.get(1).or_else(|| c.get(2)).map(|m| m.as_str().to_string())
}

/// Restores escaped (\/, \u0026, &amp;) characters.
fn unescape(text: &str) -> String {
    text.replace("\\/", "/").replace("\\u0026", "&").replace("&amp;", "&").replace("\\u002F", "/")
}

/// Video file links (m3u8, mp4) in the code of a page, relative ones too (<video src="/x.mp4">).
fn find_media_urls(text: &str, page_url: &str) -> Vec<String> {
    let tags = VIDEO_SRC_RE
        .captures_iter(text)
        .filter_map(|c| join_url(page_url, &c[1]))
        .filter(|u| MEDIA_PATH_RE.is_match(without_query(u)));
    let mut urls: Vec<String> = Vec::new();
    for u in MEDIA_RE.find_iter(text).map(|m| m.as_str().to_string()).chain(tags) {
        if !urls.contains(&u) {
            urls.push(u);
        }
    }
    urls
}

/// "PT1H2M3S" or plain seconds.
fn parse_duration(text: &str) -> Option<f64> {
    let text = text.trim();
    let secs = match text.parse::<f64>() {
        Ok(v) => v,
        Err(_) => {
            let c = ISO_DURATION_RE.captures(text)?;
            let part = |i: usize| c.get(i).and_then(|m| m.as_str().parse::<f64>().ok()).unwrap_or(0.0);
            part(1) * 86400.0 + part(2) * 3600.0 + part(3) * 60.0 + part(4)
        }
    };
    (secs.is_finite() && secs > 0.0).then_some(secs)
}

/// The page's own data about the main video: (links, length). The links may include the page of an
/// embedded player, not only video files.
fn page_hints(text: &str) -> (Vec<String>, Option<f64>) {
    fn video_objects<'a>(v: &'a Value, out: &mut Vec<&'a Value>) {
        match v {
            Value::Array(a) => a.iter().for_each(|x| video_objects(x, out)),
            Value::Object(o) => {
                let is_video = |t: &Value| t.as_str() == Some("VideoObject");
                if v["@type"].as_array().map_or_else(|| is_video(&v["@type"]), |a| a.iter().any(is_video)) {
                    out.push(v);
                }
                o.values().for_each(|x| video_objects(x, out));
            }
            _ => {}
        }
    }
    let mut urls: Vec<String> = Vec::new();
    let mut duration = None;
    let docs: Vec<Value> = JSON_LD_RE.captures_iter(text).filter_map(|c| serde_json::from_str(c[1].trim()).ok()).collect();
    let mut videos = Vec::new();
    docs.iter().for_each(|d| video_objects(d, &mut videos));
    // several VideoObjects: may be a list of recommendations, it does not tell which is the main
    // video
    if let [v] = videos[..] {
        urls.extend(["contentUrl", "embedUrl"].iter().map(|k| s(v, k).to_string()));
        duration = v["duration"].as_f64().filter(|d| *d > 0.0).or_else(|| parse_duration(s(v, "duration")));
    }
    let mut item_durations = Vec::new();
    for tag in META_RE.find_iter(text) {
        let name = META_NAME_RE.captures(tag.as_str()).map(|c| c[1].to_string());
        let (Some(name), Some(content)) = (name, meta_content(tag.as_str())) else { continue };
        match name.to_lowercase().as_str() {
            "og:video" | "og:video:url" | "og:video:secure_url" => urls.push(content),
            "og:video:duration" | "video:duration" => duration = duration.or_else(|| parse_duration(&content)),
            "duration" => item_durations.push(content),
            _ => {}
        }
    }
    if let [d] = &item_durations[..] {
        duration = duration.or_else(|| parse_duration(d));
    }
    urls.retain(|u| !u.trim().is_empty());
    (urls, duration)
}

/// Scan the page and its iframes for video links. `fetch(url, referer)` returns the page text (or
/// None).
pub fn scan_page(fetch: impl Fn(&str, Option<&str>) -> Option<String>, page_url: &str, max_pages: usize) -> PageScan {
    let mut out = PageScan::default();
    let mut queue: VecDeque<(String, Option<String>, u32)> = [(page_url.to_string(), None, 0)].into();
    let mut done = BTreeSet::new();
    while let Some((url, referer, depth)) = queue.pop_front() {
        if done.len() >= max_pages {
            break;
        }
        if !done.insert(url.clone()) {
            continue;
        }
        let Some(text) = fetch(&url, referer.as_deref()) else { continue };
        let text = unescape(&text);
        if depth == 0 {
            out.title = page_title(&text);
            out.image = meta_value(&text, "og:image").and_then(|i| join_url(&url, i.trim())).unwrap_or_default();
        }
        let (hints, duration) = page_hints(&text);
        out.duration = out.duration.or(duration);
        let mut frames: Vec<String> = Vec::new();
        for u in hints.iter().filter_map(|h| join_url(&url, h.trim())) {
            if MEDIA_PATH_RE.is_match(without_query(&u)) {
                out.main_urls.push(u.clone());
                out.urls.push(u);
            } else {
                frames.push(u);
            }
        }
        out.urls.extend(find_media_urls(&text, &url));
        if depth < 2 {
            frames.extend(IFRAME_RE.captures_iter(&text).filter_map(|c| join_url(&url, &c[1])));
            frames.retain(|f| f.starts_with("http") && !is_ad_url(f));
            queue.extend(frames.into_iter().take(5).map(|f| (f, Some(url.clone()), depth + 1)));
        }
    }
    let mut seen = BTreeSet::new();
    out.urls.retain(|u| !is_ad_url(u) && seen.insert(u.clone()));
    // stable sort: the main video first, previews last, otherwise m3u8 first
    let main_urls = &out.main_urls;
    out.urls.sort_by_key(|u| {
        let junk = is_junk(u);
        (junk || !main_urls.contains(u), junk, !without_query(u).to_lowercase().trim_end_matches('/').ends_with(".m3u8"))
    });
    out
}

// ---------- the result of yt-dlp ----------

/// Was it found by the handler of "unknown sites" (not by that of a known video site).
pub fn is_generic(info: &Value) -> bool {
    let is = |name: &str| ["extractor_key", "extractor"].iter().any(|k| s(info, k).eq_ignore_ascii_case(name));
    is("generic") || is_html5(info)
}

/// A plain `<video>` element of the page (yt-dlp reports it under its own name).
fn is_html5(info: &Value) -> bool {
    s(info, "extractor_key").eq_ignore_ascii_case("HTML5MediaEmbed") || s(info, "extractor").eq_ignore_ascii_case("html5")
}

/// yt-dlp titles `<video>` elements with the page title and a number: "Film (1)". The number is
/// not part of the title and must not get into the file name.
pub fn drop_title_numbers(info: &mut Value) {
    if is_html5(info)
        && let Some(title) = NUMBERED_RE.captures(s(info, "title")).map(|c| c[1].to_string())
    {
        info["title"] = Value::String(title);
    }
    if let Some(entries) = info.get_mut("entries").and_then(Value::as_array_mut) {
        entries.iter_mut().for_each(drop_title_numbers);
    }
}

/// Is the entered link itself the video file (then there is nothing to search).
pub fn is_direct(info: &Value, url: &str) -> bool {
    info.get("direct").and_then(Value::as_bool) == Some(true) || DIRECT_RE.is_match(without_query(url))
}

/// The videos of an unknown site if yt-dlp found several (else empty). One video needs one
/// downloadable link, so of the qualities given as separate files only the best is kept.
pub fn page_videos(info: &Value) -> Vec<Value> {
    if !is_generic(info) {
        return Vec::new();
    }
    let entries = info.get("entries").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let mut out = Vec::new();
    for e in entries {
        let Some(formats) = e.get("formats").and_then(Value::as_array).filter(|f| !f.is_empty()) else { continue };
        if !video_heights(e).1 {
            continue;
        }
        let mut e = e.clone();
        if !formats.iter().any(|f| !s(f, "manifest_url").is_empty()) {
            e["formats"] = Value::Array(formats[formats.len() - 1..].to_vec());
        }
        out.push(e);
    }
    out
}

/// The direct link of the video: the playlist (m3u8) if there is one, else that of the best format.
pub fn media_url_of(info: &Value) -> String {
    let formats = info.get("formats").and_then(Value::as_array).map(Vec::as_slice).unwrap_or(&[]);
    let manifest = formats.iter().rev().map(|f| s(f, "manifest_url")).find(|u| !u.is_empty());
    let best = || formats.iter().rev().map(|f| s(f, "url")).find(|u| !u.is_empty());
    manifest.or_else(best).unwrap_or_else(|| s(info, "url")).to_string()
}

// ---------- ranking ----------

/// A possible video.
#[derive(Default, Debug)]
pub struct Candidate {
    pub url: String,
    pub info: Value,
    pub duration: Option<f64>,
    pub height: Option<i64>,
    /// yt-dlp found it on the page (not we in the code)
    pub seed: bool,
    /// it can be requested with these headers (the address of the page or the embedded player; the
    /// server sometimes ties the link to the browser's name too)
    pub referer: String,
    pub user_agent: String,
    /// it turned out that there is no video behind the link (a web page or a picture)
    pub bogus: bool,
    junk: bool,
    /// the page calls this its main video
    hinted: bool,
}

impl Candidate {
    pub fn new(url: String, info: Value, scan: &PageScan, seed: bool) -> Candidate {
        Candidate {
            duration: num(&info, "duration"),
            height: video_heights(&info).0.first().copied(),
            referer: String::new(),
            user_agent: USER_AGENT.into(),
            bogus: false,
            junk: is_junk(&url),
            hinted: scan.main_urls.iter().any(|m| same_file(m, &url)),
            url,
            info,
            seed,
        }
    }

    pub fn with_referer(mut self, referer: &str) -> Candidate {
        self.referer = referer.into();
        self
    }

    /// Is this the main video of the page. A matching length is the strongest sign. The og:video is
    /// often only a short preview, so for a short video the link alone is not enough.
    pub fn is_main(&self, page_duration: Option<f64>) -> bool {
        match (page_duration, self.duration) {
            (Some(p), Some(d)) => (p - d).abs() <= (p * 0.05).max(3.0),
            (_, d) => self.hinted && !self.junk && d.is_none_or(|d| d >= SHORT),
        }
    }
}

/// Is a single yt-dlp result acceptable without further search.
pub fn trusted(c: &Candidate, page_duration: Option<f64>) -> bool {
    c.is_main(page_duration) || (page_duration.is_none() && !c.junk && c.duration.is_some_and(|d| d >= LONG_ENOUGH))
}

/// The order of the videos (the most likely first; only the best quality of the same video), and
/// whether the first is clear. If so, only the first counts.
pub fn decide(cands: &[Candidate], page_duration: Option<f64>) -> (Vec<usize>, bool) {
    // a video of unknown length goes before the short ones (ads) and after the long ones
    let length = |c: &Candidate| c.duration.unwrap_or(SHORT);
    let mut order: Vec<usize> = (0..cands.len()).collect();
    order.sort_by(|a, b| {
        let key = |i: usize| (!cands[i].is_main(page_duration), cands[i].junk);
        key(*a)
            .cmp(&key(*b))
            .then(length(&cands[*b]).total_cmp(&length(&cands[*a])))
            .then(cands[*b].height.cmp(&cands[*a].height))
    });
    // same length: the same video in another quality, the higher resolution is kept
    let mut groups: Vec<usize> = Vec::new();
    for i in order {
        let same = groups.iter_mut().find(|g| match (cands[**g].duration, cands[i].duration) {
            (Some(a), Some(b)) => (a - b).abs() <= 1.0 && cands[**g].junk == cands[i].junk,
            _ => false,
        });
        match same {
            Some(g) if cands[i].height > cands[*g].height => *g = i,
            Some(_) => {}
            None => groups.push(i),
        }
    }
    let Some(&first) = groups.first() else { return (groups, true) };
    if !cands[first].junk {
        groups.retain(|i| !cands[*i].junk);
    }
    groups.truncate(MAX_CHOICES);
    let clear = cands[first].is_main(page_duration)
        || groups[1..].iter().all(|i| match (cands[first].duration, cands[*i].duration) {
            // the rest are much shorter: ads or trailers
            (Some(a), Some(b)) => a >= SHORT && b < a * 0.3,
            _ => false,
        });
    (groups, clear)
}

// ---------- measuring and pictures from the network video ----------

/// The common ffmpeg/ffprobe input options for a network video.
fn net_input(cmd: &mut std::process::Command, c: &Candidate) {
    let referer = c.referer.replace(['\r', '\n'], "");
    cmd.args(["-user_agent", &c.user_agent, "-headers", &format!("Referer: {referer}\r\n"), "-i", &c.url]);
}

fn is_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

/// Length and picture height with ffprobe (yt-dlp does not know these for plain video files).
fn probe_url(c: &Candidate) -> (Option<f64>, Option<i64>) {
    let Some(ffprobe) = tools::find("ffprobe").filter(|_| is_http(&c.url)) else { return (None, None) };
    let mut cmd = quiet_command(&ffprobe.to_string_lossy());
    cmd.args(["-v", "error", "-print_format", "json", "-show_entries", "format=duration:stream=height"]);
    net_input(&mut cmd, c);
    let Some(d) = output_with_timeout(&mut cmd, NET_LIMIT).and_then(|o| serde_json::from_slice::<Value>(&o).ok()) else {
        return (None, None);
    };
    let height = d["streams"].as_array().and_then(|a| a.iter().filter_map(|st| st["height"].as_i64()).max());
    (parse_duration(s(&d["format"], "duration")), height.filter(|h| *h > 0))
}

/// Is the start of the downloaded data a web page or a picture. On some sites the link advertised
/// as a video is really a web page, or (with an expired or incomplete link) a tiny picture.
fn not_video(head: &[u8]) -> bool {
    let text = String::from_utf8_lossy(head).trim_start_matches('\u{feff}').trim_start().to_lowercase();
    ["<!doctype html", "<html", "<head", "<body"].iter().any(|t| text.starts_with(t))
        || [&b"GIF8"[..], b"\x89PNG", b"\xff\xd8\xff"].iter().any(|m| head.starts_with(m))
}

/// The first few bytes of the data behind the link (None if not available).
fn first_bytes(c: &Candidate) -> Option<Vec<u8>> {
    use std::io::Read;
    let mut resp = ureq::get(&c.url)
        .config()
        .timeout_global(Some(NET_LIMIT))
        .build()
        .header("User-Agent", &c.user_agent)
        .header("Referer", &c.referer)
        .header("Range", "bytes=0-511")
        .call()
        .ok()?;
    let mut head = Vec::new();
    resp.body_mut().as_reader().take(512).read_to_end(&mut head).ok()?;
    Some(head)
}

/// Fills in the missing lengths and heights, several videos at a time; marks what is not a video as
/// `bogus`.
pub fn measure(cands: &mut [Candidate]) {
    let mut todo: Vec<&mut Candidate> = cands.iter_mut().filter(|c| c.duration.is_none() || c.height.is_none()).collect();
    for part in todo.chunks_mut(MEASURE_AT_ONCE) {
        std::thread::scope(|scope| {
            for c in part {
                scope.spawn(move || {
                    let (duration, height) = probe_url(c);
                    c.duration = c.duration.or(duration);
                    c.height = c.height.or(height);
                    // a real video has a length: only the suspicious ones are requested separately
                    c.bogus = duration.is_none() && is_http(&c.url) && first_bytes(c).is_some_and(|h| not_video(&h));
                });
            }
        });
    }
}

/// One frame of each video (at about 10%) as a data: URL, for the picker dialog.
pub fn previews(cands: &[&Candidate]) -> Vec<Option<String>> {
    use base64::Engine;
    let grab = |c: &Candidate| -> Option<String> {
        let ffmpeg = tools::find("ffmpeg").filter(|_| is_http(&c.url))?;
        let mut cmd = quiet_command(&ffmpeg.to_string_lossy());
        cmd.args(["-v", "error", "-ss", &format!("{:.2}", c.duration.unwrap_or(0.0) * 0.1)]);
        net_input(&mut cmd, c);
        cmd.args(["-map", "0:v:0", "-frames:v", "1", "-vf", "scale=320:-2", "-f", "image2pipe", "-c:v", "mjpeg", "-"]);
        let jpg = output_with_timeout(&mut cmd, NET_LIMIT).filter(|d| !d.is_empty())?;
        Some(format!("data:image/jpeg;base64,{}", base64::engine::general_purpose::STANDARD.encode(jpg)))
    };
    std::thread::scope(|scope| {
        let handles: Vec<_> = cands.iter().map(|c| scope.spawn(move || grab(c))).collect();
        handles.into_iter().map(|h| h.join().ok().flatten()).collect()
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn oldal_cime() {
        assert_eq!(page_title("<title>Film &#8211; Oldal&#x27;s\n &quot;1&quot; &#99999999; &#xD800;</title>"), "Film – Oldal's \"1\" &#99999999; &#xD800;");
    }

    fn one_page(html: &str) -> PageScan {
        scan_page(|_, _| Some(html.to_string()), "https://a.hu/x/oldal", 1)
    }

    #[test]
    fn media_linkek() {
        let html = r#"<video src="https:\/\/cdn.x\/preview.mp4"></video> "https://cdn.x/v.mp4?t=1" 'https://cdn.x/main.m3u8'"#;
        assert_eq!(one_page(html).urls, ["https://cdn.x/main.m3u8", "https://cdn.x/v.mp4?t=1", "https://cdn.x/preview.mp4"]);
        assert_eq!(one_page(r#"<video><source type="video/mp4" src="/film.mp4"></video>"#).urls, ["https://a.hu/film.mp4"]);
        let pages = |u: &str, _r: Option<&str>| match u {
            "https://a.hu/oldal" => Some(r#"<iframe src="/beagyazott"></iframe>"#.to_string()),
            "https://a.hu/beagyazott" => Some("https://cdn.a.hu/x.m3u8".to_string()),
            _ => None,
        };
        assert_eq!(scan_page(pages, "https://a.hu/oldal", 6).urls, ["https://cdn.a.hu/x.m3u8"]);
        assert_eq!(join_url("https://a.hu/x/y.html", "z.html").as_deref(), Some("https://a.hu/x/z.html"));
        assert_eq!(join_url("https://a.hu/x", "//b.hu/q").as_deref(), Some("https://b.hu/q"));
    }

    #[test]
    fn tokenes_linkek() {
        // the token after the slash is part of the link too (else we get a tiny picture instead of
        // a video)
        let html = r#"a: 'https://a.hu/get_file/1/763_720p.mp4/?v-acctoken=Nz%3D', b: 'https://a.hu/f.mp4/index.m3u8?t=1', c="[720p]https://a.hu/1.mp4,[480p]https://a.hu/2.mp4""#;
        assert_eq!(one_page(html).urls, ["https://a.hu/f.mp4/index.m3u8?t=1", "https://a.hu/get_file/1/763_720p.mp4/?v-acctoken=Nz%3D", "https://a.hu/1.mp4", "https://a.hu/2.mp4"]);
        assert_eq!(short_name("https://a.hu/get_file/763.mp4/?x=1"), "a.hu / 763.mp4");
        assert!(same_file("https://a.hu/763.mp4/?x=1", "https://a.hu/763.mp4"));
    }

    #[test]
    fn nem_video_es_cim() {
        assert!(not_video(b"\n <!DOCTYPE html><html>") && not_video(b"GIF89a\x01\x00"));
        assert!(!not_video(b"\x00\x00\x00\x20ftypisom") && !not_video(b"#EXTM3U\n") && !not_video(b"<?xml version=\"1.0\"?><MPD>") && !not_video(b""));
        assert_eq!(one_page(r#"<title>Oldal</title><meta property="og:title" content="It's &quot;jó&quot;">"#).title, "It's \"jó\"");
        assert_eq!(one_page("<title>\n Film &#039;A&#039; </title>").title, "Film 'A'");
    }

    #[test]
    fn reklam_felismeres() {
        for ad in ["https://s.magsrv.com/v.mp4", "https://MAGSRV.com:443/v.mp4", "https://ad.doubleclick.net/x.m3u8?a=1"] {
            assert!(is_ad_url(ad), "{ad}");
        }
        assert!(!is_ad_url("https://nemmagsrv.com/v.mp4"));
        assert!(!is_ad_url("https://cdn.x/v.mp4?ref=magsrv.com"));
        assert!(is_junk("https://cdn.x/ads/v.mp4") && is_junk("https://ads.x.hu/v.mp4") && is_junk("https://cdn.x/pre-roll_1.mp4"));
        assert!(!is_junk("https://cdn.x/uploads/adam.mp4") && !is_junk("https://cdn.x/v.mp4?x=/ads/"));
        // links and iframes of ad servers are left out
        let pages = |u: &str, _r: Option<&str>| match u {
            "https://a.hu/o" => Some(r#"<iframe src="https://a.exoclick.com/f"></iframe>"https://v.exosrv.com/r.mp4" "https://c.hu/f.mp4""#.to_string()),
            _ => panic!("nem kellett volna lekérni: {u}"),
        };
        assert_eq!(scan_page(pages, "https://a.hu/o", 6).urls, ["https://c.hu/f.mp4"]);
    }

    #[test]
    fn oldal_adatai() {
        let html = r#"<script type="application/ld+json">{"@graph":[{"@type":["VideoObject"],"contentUrl":"https:\/\/c.hu\/fo.mp4","duration":"PT1H2M3S"}]}</script>
            "https://c.hu/masik.m3u8""#;
        let r = one_page(html);
        assert_eq!(r.urls, ["https://c.hu/fo.mp4", "https://c.hu/masik.m3u8"]);
        assert_eq!(r.main_urls, ["https://c.hu/fo.mp4"]);
        assert_eq!(r.duration, Some(3723.0));
        // list of recommendations: it does not tell which is the main video
        let list = r#"<script type="application/ld+json">[{"@type":"VideoObject","contentUrl":"https://c.hu/1.mp4","duration":"PT5M"},{"@type":"VideoObject","contentUrl":"https://c.hu/2.mp4"}]</script>"#;
        let r = one_page(list);
        assert!(r.main_urls.is_empty() && r.duration.is_none() && r.urls.len() == 2);
        let meta = r#"<meta content="//c.hu/og.mp4" property="og:video"><meta property="video:duration" content="754">"#;
        let r = one_page(meta);
        assert_eq!((r.main_urls[0].as_str(), r.duration), ("https://c.hu/og.mp4", Some(754.0)));
        assert_eq!(parse_duration("PT0S"), None);
        assert_eq!(parse_duration("T5"), None);
    }

    fn cand(url: &str, duration: Option<f64>, height: i64, scan: &PageScan) -> Candidate {
        let mut c = Candidate::new(url.into(), json!({}), scan, false);
        c.duration = duration;
        c.height = Some(height);
        c
    }

    #[test]
    fn valasztas() {
        let none = PageScan::default();
        // length before resolution: a 4K ad does not get ahead of the film
        let c = [cand("https://c/r.mp4", Some(30.0), 2160, &none), cand("https://c/f.mp4", Some(1500.0), 720, &none)];
        assert_eq!(decide(&c, None), (vec![1, 0], true));
        // the same video in two qualities
        let c = [cand("https://c/480.mp4", Some(900.4), 480, &none), cand("https://c/1080.mp4", Some(900.0), 1080, &none)];
        assert_eq!(decide(&c, None), (vec![1], true));
        // two videos of similar length: the user chooses
        let c = [cand("https://c/a.mp4", Some(600.0), 720, &none), cand("https://c/b.mp4", Some(500.0), 720, &none)];
        assert_eq!(decide(&c, None), (vec![0, 1], false));
        // ... but if the page gives the length of the main video, it is clear
        assert_eq!(decide(&c, Some(501.0)), (vec![1, 0], true));
        // unknown length: goes before the short ad, but is not certain
        let c = [cand("https://c/r.mp4", Some(20.0), 720, &none), cand("https://c/f.m3u8", None, 720, &none)];
        assert_eq!(decide(&c, None), (vec![1, 0], false));
        // a preview cannot be chosen if there is anything else
        let c = [cand("https://c/trailer.mp4", Some(120.0), 720, &none), cand("https://c/f.mp4", Some(90.0), 720, &none)];
        assert_eq!(decide(&c, None), (vec![1], true));
        assert_eq!(decide(&[], None), (vec![], true));
        // the og:video is a short preview: it does not count as the main video
        let og = PageScan { main_urls: vec!["https://c/og.mp4".into()], ..Default::default() };
        let c = [cand("https://c/og.mp4", Some(10.0), 720, &og), cand("https://c/f.mp4", Some(700.0), 720, &og)];
        assert_eq!(decide(&c, None), (vec![1, 0], true));
    }

    #[test]
    fn ytdlp_talalata() {
        let none = PageScan::default();
        assert!(trusted(&cand("https://c/f.mp4", Some(600.0), 720, &none), None));
        assert!(!trusted(&cand("https://c/f.mp4", Some(30.0), 720, &none), None));
        assert!(!trusted(&cand("https://c/f.mp4", None, 720, &none), None));
        assert!(!trusted(&cand("https://c/f.mp4", Some(600.0), 720, &none), Some(2400.0)));
        assert!(trusted(&cand("https://c/f.mp4", Some(30.0), 720, &none), Some(31.0)));
        let list = json!({"extractor_key": "Generic", "entries": [
            {"title": "a", "formats": [{"url": "https://c/480.mp4", "height": 480}, {"url": "https://c/720.mp4", "height": 720}]},
            {"title": "b", "url": "https://youtube.com/x"}]});
        let v = page_videos(&list);
        assert_eq!(v.len(), 1);
        assert_eq!(media_url_of(&v[0]), "https://c/720.mp4");
        assert_eq!(video_heights(&v[0]).0, [720]);
        let mut html5 = json!({"extractor_key": "HTML5MediaEmbed", "extractor": "html5", "title": "Film (2024) (1)", "entries": [{"extractor": "html5", "title": "B (2)"}]});
        assert!(is_generic(&html5) && !is_generic(&json!({"extractor_key": "Vimeo"})));
        drop_title_numbers(&mut html5);
        assert_eq!((s(&html5, "title"), s(&html5["entries"][0], "title")), ("Film (2024)", "B"));
        let mut other = json!({"extractor_key": "Vimeo", "title": "Rész (1)"});
        drop_title_numbers(&mut other);
        assert_eq!(s(&other, "title"), "Rész (1)");
        assert!(page_videos(&json!({"extractor_key": "YoutubeTab", "entries": list["entries"]})).is_empty());
        assert!(is_direct(&json!({}), "https://c/f.MP4?x=1") && !is_direct(&json!({}), "https://c/f.html"));
    }
}
