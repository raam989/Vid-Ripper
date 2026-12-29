// Fetching the video info with yt-dlp, with estimated progress. The exact progress is not
// available: it is estimated from yt-dlp's messages and the elapsed time (grows up to 90% while it
// lasts).
import { Channel, invoke } from "@tauri-apps/api/core";
import type { PlEntry } from "./components/PlaylistDialog.svelte";
import { advanceFetchPct, FETCH_CAP, type SubChoice } from "./format";
import { t } from "./i18n";

export const FETCH_STALL_SECONDS = 45;

/** What the Rust side returns about the video (ytdlp::VideoInfo). */
export interface VideoInfo {
  kind: "video" | "playlist";
  url: string;
  id: string;
  title: string;
  uploader: string;
  extractor: string;
  is_youtube: boolean;
  thumbnail: string;
  duration: number | null;
  upload_date: string;
  live_status: string;
  is_live: boolean;
  started: number | null;
  heights: number[];
  has_video: boolean;
  sizes: Record<string, [number, boolean]>;
  hdr_heights: number[];
  hdr_sizes: Record<string, [number, boolean]>;
  subs: SubChoice[];
  basename: string;
  media_url: string | null;
  entries: PlEntry[];
  capped: boolean;
  /** if it is not clear which is the main video of the page: the videos to choose from (else empty) */
  choices: VideoInfo[];
  /** for the picker dialog: a frame of the video, the picture height and where the file is */
  preview: string | null;
  media_height: number | null;
  media_name: string;
  /** headers needed for the direct video link if the browser window found it (else null) */
  referer: string | null;
  user_agent: string | null;
  /** on unknown sites the title to write into the file (otherwise null) */
  file_title: string | null;
}

export const fetcher = $state({ busy: false, pct: 0, stage: "", t0: 0 });

let currentId = "";
let tick: ReturnType<typeof setInterval> | undefined;
let stall: ReturnType<typeof setTimeout> | undefined;

function stopTimers() {
  clearInterval(tick);
  clearTimeout(stall);
}

/** The status line text while fetching. */
export function fetchStatus(): string {
  const secs = Math.floor((Date.now() - fetcher.t0) / 1000);
  return t("Videó adatainak lekérése: {x}%  ({fetch_stage}, {secs} mp)", { x: Math.floor(fetcher.pct), fetch_stage: fetcher.stage, secs });
}

/** Start the fetch. If it takes 45 s, `onStall` runs (it may offer a retry). On cancel (cancelFetch
 *  or a new fetch) the error text is "cancelled". */
export async function fetchVideo(link: string, onStall: () => void): Promise<VideoInfo> {
  if (currentId) cancelFetch();
  const id = (currentId = `fetch${Date.now()}`);
  Object.assign(fetcher, { busy: true, pct: 2, stage: t("Indul"), t0: Date.now() });
  stopTimers();
  // the bar moves slowly even if the site says nothing, so it is visibly alive
  tick = setInterval(() => {
    if (fetcher.pct < FETCH_CAP) fetcher.pct += (FETCH_CAP - fetcher.pct) * 0.02;
  }, 500);
  stall = setTimeout(() => id === currentId && onStall(), FETCH_STALL_SECONDS * 1000);
  const channel = new Channel<string>();
  channel.onmessage = (msg) => {
    if (id !== currentId) return;
    if (msg === "\u0001sniff") {
      // yt-dlp found no proper video: searching the page source
      fetcher.pct = Math.max(fetcher.pct, 93);
      fetcher.stage = t("Videó keresése az oldalon");
      return;
    }
    const [pct, stage] = advanceFetchPct(fetcher.pct, msg);
    fetcher.pct = Math.max(fetcher.pct, pct);
    if (stage) fetcher.stage = stage;
  };
  try {
    const info = await invoke<VideoInfo>("fetch_info", { fetchId: id, url: link, onMessage: channel });
    if (id !== currentId) throw "cancelled"; // cancelled meanwhile, drop the result
    return info;
  } catch (e) {
    throw id !== currentId ? "cancelled" : String(e);
  } finally {
    if (id === currentId) {
      currentId = "";
      fetcher.busy = false;
      stopTimers();
    }
  }
}

/** Search in a browser window: the page opens in a separate window, and the details of the video
 *  started there come back. null: the window was closed, or a new search started. */
export const finder = $state({ id: "" });

export async function findInBrowser(link: string): Promise<VideoInfo | null> {
  cancelFind();
  const id = `find${Date.now()}`;
  finder.id = id;
  const texts = {
    title: t("Keresés"),
    hint: t("Indítsd el a videót. Ha előtte reklám megy, várd meg a végét."),
    short: t("Eddig csak egy rövid videó indult el ({x}). Ha ez reklám, várd meg a végét."),
    found: t("Megvan a videó: {x}"),
    unsupported: t("Ezt a videót nem tudom letölteni: az oldal védi, vagy különleges módon küldi."),
    cancel: t("Mégse"),
    accept: t("Ezt kérem"),
    back: t("Vissza"),
    pick: t("Videó kijelölése"),
    unpick: t("Kijelölés törlése"),
    picking: t("Kattints arra a helyre, ahol a videó van. Ilyenkor az oldal nem kapja meg a kattintást."),
    picked: t("Kijelölve, csak ezt figyelem. Indítsd el itt a videót."),
    away: t("Az oldal máshová vitt, valószínűleg egy reklám miatt. A „Vissza” gombbal visszatérsz a videóhoz."),
    blocked: t("Letiltottam egy átirányítást ide: {x}. Valószínűleg reklám, indítsd el nyugodtan a videót."),
    open: t("Mégis megnyitom"),
  };
  try {
    const r = await invoke<VideoInfo | null>("find_in_browser", { findId: id, url: link, texts });
    return finder.id === id ? r : null;
  } catch (e) {
    if (finder.id !== id || String(e) === "cancelled") return null;
    throw e;
  } finally {
    if (finder.id === id) finder.id = "";
  }
}

export function cancelFind() {
  if (finder.id) invoke("cancel", { id: finder.id });
  finder.id = "";
}

export function cancelFetch() {
  if (!currentId) return;
  invoke("cancel", { id: currentId });
  currentId = "";
  fetcher.busy = false;
  stopTimers();
}
