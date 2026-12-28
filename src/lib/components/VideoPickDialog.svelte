<script lang="ts">
  // Several possible videos on an unknown site: the user picks one (picture, length, resolution).
  // The most likely one comes first. One click selects.
  import type { VideoInfo } from "../fetcher.svelte";
  import { formatDuration } from "../format";
  import { t } from "../i18n";
  import Dialog from "./Dialog.svelte";

  let { videos, onresult }: { videos: VideoInfo[]; onresult: (index: number) => void } = $props();
</script>

<Dialog onclose={() => onresult(-1)} width={540}>
  <h2>{t("Melyik videót szeretnéd?")}</h2>
  <p class="note">{t("Az oldalon több videót találtam, és nem egyértelmű, melyik a fő videó.")}</p>
  <div class="list">
    {#each videos as v, i (i)}
      <button class="item" onclick={() => onresult(i)}>
        <span class="thumb">{#if v.preview}<img src={v.preview} alt="" />{/if}</span>
        <span class="text">
          <span class="main">{v.duration ? formatDuration(v.duration) : t("Ismeretlen hossz")}{v.media_height ? ` · ${v.media_height}p` : ""}</span>
          <span class="name" title={v.media_name}>{v.media_name}</span>
        </span>
      </button>
    {/each}
  </div>
  <div class="actions"><button class="btn secondary" onclick={() => onresult(-1)}>{t("Mégse")}</button></div>
</Dialog>

<style>
  h2 { font-size: 14px; margin: 0; }
  .note { color: var(--GREY); font-size: 12px; margin: 2px 0 10px; }
  .list { display: flex; flex-direction: column; gap: 6px; overflow-y: auto; min-height: 0; }
  .item {
    display: flex; align-items: center; gap: 12px; padding: 8px; width: 100%; flex: none; text-align: left; font: inherit; color: var(--TEXT);
    background: var(--PANEL); border: 1px solid var(--BORDER); border-radius: var(--radius); cursor: pointer;
  }
  .item:hover, .item:focus-visible { border-color: var(--ACCENT); outline: none; }
  .thumb { width: 128px; height: 72px; flex: none; border-radius: var(--radius); overflow: hidden; background: var(--CHIP); }
  .thumb img { width: 100%; height: 100%; object-fit: cover; display: block; }
  .text { display: flex; flex-direction: column; gap: 3px; min-width: 0; }
  .main { font-size: 13px; font-weight: 600; }
  .name { color: var(--GREY); font-size: 11px; overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .actions { display: flex; justify-content: flex-end; margin-top: 16px; }
  .actions .btn { min-width: 90px; }
</style>
