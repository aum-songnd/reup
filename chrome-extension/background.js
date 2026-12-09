const STORAGE_KEY = "tab_media_urls";

function cleanMediaUrl(rawUrl) {
  try {
    const u = new URL(rawUrl);
    u.searchParams.delete("bytestart");
    u.searchParams.delete("byteend");
    return u.toString();
  } catch {
    return rawUrl;
  }
}

function isMediaCandidate(url) {
  if (!url || !url.startsWith("http")) return false;
  const lower = url.toLowerCase();
  if (!lower.includes("fbcdn.net") && !lower.includes("cdninstagram.com")) return false;
  return lower.includes(".mp4") || lower.includes("/v/t42.") || lower.includes("/v/t2/");
}

function parseMediaMeta(url) {
  const lower = url.toLowerCase();
  let kind = "video";
  let bitrate = 0;
  if (lower.includes("dash_audio") || lower.includes("audio_only") || lower.includes("mime_type=audio") || lower.includes("/m78/")) {
    kind = "audio";
  }
  try {
    const u = new URL(url);
    const efg = u.searchParams.get("efg");
    if (efg) {
      const b64 = efg.replace(/-/g, "+").replace(/_/g, "/");
      const jsonStr = atob(b64);
      const lowerJson = jsonStr.toLowerCase();
      if (lowerJson.includes("audio") || lowerJson.includes("mp4a") || lowerJson.includes("opus")) {
        kind = "audio";
      }
      const parsed = JSON.parse(jsonStr);
      if (typeof parsed.bitrate === "number") {
        bitrate = parsed.bitrate;
      }
    }
  } catch {}
  return { kind, bitrate };
}

chrome.webRequest.onBeforeRequest.addListener(
  (details) => {
    if (details.tabId < 0 || !isMediaCandidate(details.url)) return;
    const cleaned = cleanMediaUrl(details.url);
    const { kind, bitrate } = parseMediaMeta(cleaned);
    chrome.storage.session.get([STORAGE_KEY], (res) => {
      const all = res[STORAGE_KEY] || {};
      const key = String(details.tabId);
      const list = Array.isArray(all[key]) ? all[key] : [];
      const filtered = list.filter((item) => item.url !== cleaned);
      filtered.push({ url: cleaned, kind, bitrate, ts: Date.now() });
      all[key] = filtered.slice(-12);
      chrome.storage.session.set({ [STORAGE_KEY]: all });
    });
  },
  { urls: ["https://*.fbcdn.net/*", "https://*.cdninstagram.com/*"] }
);

chrome.tabs.onRemoved.addListener((tabId) => {
  chrome.storage.session.get([STORAGE_KEY], (res) => {
    const all = res[STORAGE_KEY] || {};
    delete all[String(tabId)];
    chrome.storage.session.set({ [STORAGE_KEY]: all });
  });
});

chrome.runtime.onMessage.addListener((msg, _sender, sendResponse) => {
  if (msg && msg.type === "GET_TAB_MEDIA" && typeof msg.tabId === "number") {
    chrome.storage.session.get([STORAGE_KEY], (res) => {
      const all = res[STORAGE_KEY] || {};
      sendResponse({ items: all[String(msg.tabId)] || [] });
    });
    return true;
  }
});
