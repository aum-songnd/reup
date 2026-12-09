let API_BASE = (localStorage.getItem("fb_reup_api_base") || "http://127.0.0.1:3000").replace(/\/+$/, "");
let selectedPageId = localStorage.getItem("fb_reup_page_id") || "";
let allPages = [];

const statusText = document.getElementById("statusText");
const serverCfgBox = document.getElementById("serverCfgBox");
const pagesBox = document.getElementById("pagesBox");
const apiBaseInput = document.getElementById("apiBaseInput");
const pageSelect = document.getElementById("pageSelect");
const pagesList = document.getElementById("pagesList");
const newPageIdInput = document.getElementById("newPageIdInput");
const newPageTokenInput = document.getElementById("newPageTokenInput");
const newPageDefaultChk = document.getElementById("newPageDefaultChk");
const addPageBtn = document.getElementById("addPageBtn");
const urlInput = document.getElementById("urlInput");
const analyzeBtn = document.getElementById("analyzeBtn");
const quickNowBtn = document.getElementById("quickNowBtn");
const scanTabBtn = document.getElementById("scanTabBtn");
const metaBox = document.getElementById("metaBox");
const previewBox = document.getElementById("previewBox");
const titleInput = document.getElementById("titleInput");
const captionInput = document.getElementById("captionInput");
const postType = document.getElementById("postType");
const schedMode = document.getElementById("schedMode");
const customWrap = document.getElementById("customWrap");
const customInput = document.getElementById("customInput");
const addBtn = document.getElementById("addBtn");
const msgBox = document.getElementById("msgBox");

function showMsg(text, isErr = false) {
  msgBox.textContent = text;
  msgBox.className = "msg " + (isErr ? "err" : "ok");
}

function clearMsg() {
  msgBox.textContent = "";
  msgBox.className = "msg";
}

async function fetchWithTimeoutAndRetry(url, options = {}, retries = 2, timeoutMs = 10000) {
  let lastErr;
  for (let attempt = 0; attempt <= retries; attempt++) {
    const ctrl = new AbortController();
    const timer = setTimeout(() => ctrl.abort(), timeoutMs);
    try {
      const resp = await fetch(url, { ...options, signal: ctrl.signal });
      clearTimeout(timer);
      if (resp.status >= 500 && attempt < retries) {
        await new Promise((r) => setTimeout(r, 400 * (attempt + 1)));
        continue;
      }
      return resp;
    } catch (e) {
      clearTimeout(timer);
      lastErr = e;
      if (attempt < retries) {
        await new Promise((r) => setTimeout(r, 400 * (attempt + 1)));
        continue;
      }
    }
  }
  throw lastErr;
}

async function openOrFocusDashboard(targetUrl, updateUrlIfExists = true) {
  try {
    const baseOrigin = new URL(API_BASE).origin;
    const tabs = await chrome.tabs.query({ url: [`${baseOrigin}/*`] });
    if (tabs && tabs.length > 0) {
      const existing = tabs[0];
      const updateOpts = updateUrlIfExists
        ? { active: true, url: targetUrl }
        : { active: true };
      await chrome.tabs.update(existing.id, updateOpts);
      if (existing.windowId !== undefined) {
        await chrome.windows.update(existing.windowId, { focused: true }).catch(() => {});
      }
      return;
    }
  } catch (_) {}
  await chrome.tabs.create({ url: targetUrl });
}

document.getElementById("openDashBtn").addEventListener("click", async () => {
  await openOrFocusDashboard(API_BASE, false);
  window.close();
});

document.getElementById("toggleCfgBtn").addEventListener("click", () => {
  apiBaseInput.value = API_BASE;
  pagesBox.classList.remove("active");
  serverCfgBox.classList.toggle("active");
});

document.getElementById("togglePagesBtn").addEventListener("click", () => {
  serverCfgBox.classList.remove("active");
  pagesBox.classList.toggle("active");
});

document.getElementById("saveApiBtn").addEventListener("click", () => {
  const val = apiBaseInput.value.trim().replace(/\/+$/, "");
  if (!val.startsWith("http")) return showMsg("URL server phải bắt đầu bằng http:// hoặc https://", true);
  API_BASE = val;
  localStorage.setItem("fb_reup_api_base", API_BASE);
  serverCfgBox.classList.remove("active");
  init();
});

pageSelect.addEventListener("change", () => {
  selectedPageId = pageSelect.value;
  localStorage.setItem("fb_reup_page_id", selectedPageId);
  syncStatusText();
});

function syncStatusText() {
  const active = allPages.find((p) => p.id === selectedPageId) || allPages[0];
  if (active) {
    statusText.textContent = `Fanpage: ${active.name}`;
    statusText.className = "status ok";
  }
}

function renderPagesUI() {
  if (!allPages.length) {
    pageSelect.innerHTML = `<option value="">Chưa có Fanpage</option>`;
    pagesList.innerHTML = `<div style="font-size:11px;color:var(--muted);">Chưa có Fanpage nào. Hãy thêm bên dưới.</div>`;
    return;
  }

  if (!selectedPageId || !allPages.some((p) => p.id === selectedPageId)) {
    const def = allPages.find((p) => p.is_default) || allPages[0];
    selectedPageId = def.id;
    localStorage.setItem("fb_reup_page_id", selectedPageId);
  }

  pageSelect.innerHTML = "";
  allPages.forEach((p) => {
    const opt = document.createElement("option");
    opt.value = p.id;
    opt.textContent = `${p.name}${p.is_default ? " (Mặc định)" : ""}`;
    if (p.id === selectedPageId) opt.selected = true;
    pageSelect.appendChild(opt);
  });

  pagesList.innerHTML = "";
  allPages.forEach((p) => {
    const row = document.createElement("div");
    row.className = "page-item";

    const info = document.createElement("div");
    info.className = "page-item-info";

    const nameEl = document.createElement("div");
    nameEl.className = "page-item-name";
    nameEl.textContent = p.name;
    if (p.is_default) {
      const badge = document.createElement("span");
      badge.className = "badge-default";
      badge.textContent = "Mặc định";
      nameEl.appendChild(badge);
    }

    const idEl = document.createElement("div");
    idEl.className = "page-item-id";
    idEl.textContent = `ID: ${p.id}`;

    info.appendChild(nameEl);
    info.appendChild(idEl);
    row.appendChild(info);

    const actions = document.createElement("div");
    actions.className = "page-actions";

    if (!p.is_default) {
      const defBtn = document.createElement("button");
      defBtn.className = "btn-ghost btn-xs";
      defBtn.textContent = "Mặc định";
      defBtn.addEventListener("click", () => setDefaultPage(p.id));
      actions.appendChild(defBtn);
    }

    if (allPages.length > 1) {
      const delBtn = document.createElement("button");
      delBtn.className = "btn-xs btn-danger-soft";
      delBtn.textContent = "Xóa";
      delBtn.addEventListener("click", () => deletePage(p.id, p.name));
      actions.appendChild(delBtn);
    }

    row.appendChild(actions);
    pagesList.appendChild(row);
  });

  syncStatusText();
}

async function loadPages() {
  const res = await fetchWithTimeoutAndRetry(`${API_BASE}/api/pages`, {}, 1, 5000);
  if (!res.ok) throw new Error("Không tải được danh sách Fanpage");
  allPages = await res.json();
  renderPagesUI();
}

async function setDefaultPage(id) {
  clearMsg();
  try {
    const res = await fetch(`${API_BASE}/api/pages/${encodeURIComponent(id)}/default`, { method: "POST" });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Không thể đặt mặc định");
    selectedPageId = id;
    localStorage.setItem("fb_reup_page_id", selectedPageId);
    await loadPages();
    showMsg(data.message || "Đã đặt làm Fanpage mặc định.");
  } catch (e) {
    showMsg(e.message, true);
  }
}

async function deletePage(id, name) {
  if (!confirm(`Xóa Fanpage "${name}" khỏi danh sách?`)) return;
  clearMsg();
  try {
    const res = await fetch(`${API_BASE}/api/pages/${encodeURIComponent(id)}/delete`, { method: "POST" });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Không thể xóa Fanpage");
    if (selectedPageId === id) {
      selectedPageId = "";
      localStorage.removeItem("fb_reup_page_id");
    }
    await loadPages();
    showMsg(data.message || "Đã xóa Fanpage.");
  } catch (e) {
    showMsg(e.message, true);
  }
}

addPageBtn.addEventListener("click", async () => {
  const page_id = newPageIdInput.value.trim();
  const access_token = newPageTokenInput.value.trim();
  const is_default = newPageDefaultChk.checked;
  if (!page_id || !access_token) {
    return showMsg("Vui lòng nhập đầy đủ Page ID và Page Access Token.", true);
  }

  clearMsg();
  addPageBtn.disabled = true;
  addPageBtn.textContent = "Đang xác thực...";
  try {
    const res = await fetch(`${API_BASE}/api/pages`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ page_id, access_token, is_default })
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Không thể thêm Fanpage");

    selectedPageId = data.id;
    localStorage.setItem("fb_reup_page_id", selectedPageId);
    newPageIdInput.value = "";
    newPageTokenInput.value = "";
    newPageDefaultChk.checked = false;
    await loadPages();
    showMsg(`Đã thêm Fanpage: ${data.name}!`);
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    addPageBtn.disabled = false;
    addPageBtn.textContent = "Thêm Fanpage";
  }
});

schedMode.addEventListener("change", () => {
  customWrap.style.display = schedMode.value === "custom" ? "block" : "none";
  if (schedMode.value === "custom" && !customInput.value) {
    const now = new Date();
    now.setMinutes(now.getMinutes() + 10 - now.getTimezoneOffset());
    customInput.value = now.toISOString().slice(0, 16);
  }
});

async function extractAndCacheDouyinFromTab(url) {
  if (!url.toLowerCase().includes("douyin.com")) return false;
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab || !tab.id || !tab.url || !tab.url.includes("douyin.com")) return false;

    const modalMatch = url.match(/modal_id=(\d+)/);
    const videoMatch = url.match(/\/video\/(\d+)/);
    const awemeId = (modalMatch && modalMatch[1]) || (videoMatch && videoMatch[1]) || "";

    const results = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      world: "MAIN",
      args: [awemeId],
      func: async (targetId) => {
        // 1. Thử gọi API nội bộ Douyin ngay trong ngữ cảnh trang (tự động có a_bogus)
        if (targetId) {
          try {
            const apiUrl = `/aweme/v1/web/aweme/detail/?aweme_id=${encodeURIComponent(targetId)}&device_platform=webapp&aid=6383&channel=channel_pc_web&pc_client_type=1&version_code=290100&version_name=29.1.0`;
            const r = await fetch(apiUrl, { credentials: "include" });
            if (r.ok) {
              const j = await r.json();
              const d = j && j.aweme_detail;
              if (d && d.video) {
                const playList = (d.video.play_addr && d.video.play_addr.url_list)
                  || (d.video.bit_rate && d.video.bit_rate[0] && d.video.bit_rate[0].play_addr && d.video.bit_rate[0].play_addr.url_list)
                  || [];
                const playUrl = playList.find(u => u && u.startsWith("http")) || "";
                const coverList = (d.video.cover && d.video.cover.url_list) || [];
                if (playUrl) {
                  return {
                    id: d.aweme_id || targetId,
                    title: d.desc || "",
                    uploader: (d.author && d.author.nickname) || "Douyin",
                    duration_secs: d.video.duration ? d.video.duration / 1000 : null,
                    width: d.video.width || null,
                    height: d.video.height || null,
                    thumbnail: coverList[0] || null,
                    play_url: playUrl
                  };
                }
              }
            }
          } catch (_) {}
        }

        // 2. Fallback: lấy trực tiếp từ thẻ <video> đang phát trên trang
        const videos = Array.from(document.querySelectorAll("video"));
        let bestVideo = videos.find(v => !v.paused && (v.currentSrc || v.src) && !(v.currentSrc || v.src).startsWith("blob:"))
          || videos.find(v => (v.currentSrc || v.src) && !(v.currentSrc || v.src).startsWith("blob:"));
        let playUrl = bestVideo ? (bestVideo.currentSrc || bestVideo.src) : "";
        if (!playUrl) {
          for (const v of videos) {
            const srcEl = Array.from(v.querySelectorAll("source")).find(s => s.src && !s.src.startsWith("blob:"));
            if (srcEl) { bestVideo = v; playUrl = srcEl.src; break; }
          }
        }
        // Tìm URL trong React Fiber/Props của thẻ <video> (Facebook/Instagram hay truyền playable_url qua props)
        if (!playUrl && videos.length > 0) {
          const seen = new Set();
          const findUrlInObj = (obj, depth) => {
            if (!obj || typeof obj !== "object" || depth > 5 || seen.has(obj)) return "";
            seen.add(obj);
            for (const key of ["playable_url_quality_hd", "browser_native_hd_url", "playable_url", "browser_native_sd_url", "video_url", "sd_src", "hd_src"]) {
              if (typeof obj[key] === "string" && obj[key].startsWith("http")) return obj[key];
            }
            for (const k of Object.keys(obj)) {
              if (k === "window" || k === "document" || k === "parent" || k === "children") continue;
              try {
                const res = findUrlInObj(obj[k], depth + 1);
                if (res) return res;
              } catch {}
            }
            return "";
          };
          for (const v of videos) {
            let cur = v;
            for (let step = 0; step < 8 && cur && !playUrl; step++) {
              const propKey = Object.keys(cur).find(k => k.startsWith("__reactProps$") || k.startsWith("__reactFiber$"));
              if (propKey) {
                playUrl = findUrlInObj(cur[propKey], 0);
                if (playUrl) { bestVideo = v; break; }
              }
              cur = cur.parentElement;
            }
            if (playUrl) break;
          }
        }
        // Quét JSON nhúng trong thẻ <script> của trang
        if (!playUrl) {
          const urlKeys = [
            /"playable_url_quality_hd"\s*:\s*"(https?:[^"]+)"/,
            /"browser_native_hd_url"\s*:\s*"(https?:[^"]+)"/,
            /"playable_url"\s*:\s*"(https?:[^"]+)"/,
            /"browser_native_sd_url"\s*:\s*"(https?:[^"]+)"/,
            /"video_url"\s*:\s*"(https?:[^"]+)"/
          ];
          const scripts = Array.from(document.querySelectorAll("script"));
          for (let i = scripts.length - 1; i >= 0 && !playUrl; i--) {
            const txt = scripts[i].textContent || "";
            if (!txt.includes("playable_url") && !txt.includes("browser_native") && !txt.includes("video_url")) continue;
            for (const re of urlKeys) {
              const m = txt.match(re);
              if (m && m[1]) {
                playUrl = m[1].replace(/\\\//g, "/").replace(/\\u0026/g, "&");
                break;
              }
            }
          }
        }
        if (!playUrl) return null;

        const titleEl = document.querySelector('[data-e2e="video-desc"], .video-info-detail h1, h1');
        const authorEl = document.querySelector('[data-e2e="video-author-name"], .account-name');
        return {
          id: targetId || String(Date.now()),
          title: (titleEl && titleEl.innerText ? titleEl.innerText.trim() : document.title.replace(/\s*-\s*抖音.*$/, "")),
          uploader: authorEl && authorEl.innerText ? authorEl.innerText.trim().replace(/^@/, "") : "Douyin",
          duration_secs: bestVideo && bestVideo.duration && isFinite(bestVideo.duration) ? bestVideo.duration : null,
          width: bestVideo && bestVideo.videoWidth ? bestVideo.videoWidth : null,
          height: bestVideo && bestVideo.videoHeight ? bestVideo.videoHeight : null,
          thumbnail: (bestVideo && bestVideo.poster) || null,
          play_url: playUrl
        };
      }
    });

    const extracted = results && results[0] && results[0].result;
    if (!extracted || !extracted.play_url) return false;

    const res = await fetch(`${API_BASE}/api/douyin/cache`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url, ...extracted })
    });
    return res.ok;
  } catch {
    return false;
  }
}

async function extractAndCacheFromTab(url, platformName) {
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    const domainCheck = platformName === "Facebook" ? "facebook.com" : "instagram.com";
    if (!tab || !tab.id || !tab.url || !tab.url.includes(domainCheck)) {
      return { ok: false, reason: null };
    }

    const results = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      world: "MAIN",
      args: [platformName],
      func: (plat) => {
        const videos = Array.from(document.querySelectorAll("video"));
        let bestVideo = videos.find(v => !v.paused && (v.currentSrc || v.src) && !(v.currentSrc || v.src).startsWith("blob:"))
          || videos.find(v => (v.currentSrc || v.src) && !(v.currentSrc || v.src).startsWith("blob:"));
        let playUrl = bestVideo ? (bestVideo.currentSrc || bestVideo.src) : "";
        if (!playUrl) {
          for (const v of videos) {
            const srcEl = Array.from(v.querySelectorAll("source")).find(s => s.src && !s.src.startsWith("blob:"));
            if (srcEl) { bestVideo = v; playUrl = srcEl.src; break; }
          }
        }
        // Tìm URL trong React Fiber/Props của thẻ <video> (Facebook/Instagram hay truyền playable_url qua props)
        if (!playUrl && videos.length > 0) {
          const seen = new Set();
          const findUrlInObj = (obj, depth) => {
            if (!obj || typeof obj !== "object" || depth > 5 || seen.has(obj)) return "";
            seen.add(obj);
            for (const key of ["playable_url_quality_hd", "browser_native_hd_url", "playable_url", "browser_native_sd_url", "video_url", "sd_src", "hd_src"]) {
              if (typeof obj[key] === "string" && obj[key].startsWith("http")) return obj[key];
            }
            for (const k of Object.keys(obj)) {
              if (k === "window" || k === "document" || k === "parent" || k === "children") continue;
              try {
                const res = findUrlInObj(obj[k], depth + 1);
                if (res) return res;
              } catch {}
            }
            return "";
          };
          for (const v of videos) {
            let cur = v;
            for (let step = 0; step < 8 && cur && !playUrl; step++) {
              const propKey = Object.keys(cur).find(k => k.startsWith("__reactProps$") || k.startsWith("__reactFiber$"));
              if (propKey) {
                playUrl = findUrlInObj(cur[propKey], 0);
                if (playUrl) { bestVideo = v; break; }
              }
              cur = cur.parentElement;
            }
            if (playUrl) break;
          }
        }
        // Quét JSON nhúng trong thẻ <script> của trang
        if (!playUrl) {
          const urlKeys = [
            /"playable_url_quality_hd"\s*:\s*"(https?:[^"]+)"/,
            /"browser_native_hd_url"\s*:\s*"(https?:[^"]+)"/,
            /"playable_url"\s*:\s*"(https?:[^"]+)"/,
            /"browser_native_sd_url"\s*:\s*"(https?:[^"]+)"/,
            /"video_url"\s*:\s*"(https?:[^"]+)"/
          ];
          const scripts = Array.from(document.querySelectorAll("script"));
          for (let i = scripts.length - 1; i >= 0 && !playUrl; i--) {
            const txt = scripts[i].textContent || "";
            if (!txt.includes("playable_url") && !txt.includes("browser_native") && !txt.includes("video_url")) continue;
            for (const re of urlKeys) {
              const m = txt.match(re);
              if (m && m[1]) {
                playUrl = m[1].replace(/\\\//g, "/").replace(/\\u0026/g, "&");
                break;
              }
            }
          }
        }
        if (!playUrl && videos.length > 0 && performance && performance.getEntriesByType) {
          const isAudioOnly = (u) => {
            const lu = u.toLowerCase();
            if (lu.includes("/m78/") || lu.includes("dash_audio") || lu.includes("audio_only") || lu.includes("mime_type=audio")) return true;
            try {
              const efg = new URL(u).searchParams.get("efg");
              if (efg) {
                const dec = atob(efg.replace(/-/g, "+").replace(/_/g, "/")).toLowerCase();
                if (dec.includes("audio") || dec.includes("mp4a") || dec.includes("opus")) return true;
              }
            } catch {}
            return false;
          };
          const getBitrate = (u) => {
            try {
              const efg = new URL(u).searchParams.get("efg");
              if (efg) {
                const parsed = JSON.parse(atob(efg.replace(/-/g, "+").replace(/_/g, "/")));
                if (typeof parsed.bitrate === "number") return parsed.bitrate;
              }
            } catch {}
            return 0;
          };
          const mp4s = performance.getEntriesByType("resource")
            .map(e => e.name)
            .filter(n => n && n.startsWith("http") && (n.includes(".mp4") || n.includes("/v/t42.") || n.includes("/v/t2/")) && (n.includes("cdninstagram.com") || n.includes("fbcdn.net")) && !isAudioOnly(n));
          if (mp4s.length) {
            mp4s.sort((a, b) => getBitrate(b) - getBitrate(a));
            const raw = mp4s[0];
            try {
              const u = new URL(raw);
              u.searchParams.delete("bytestart");
              u.searchParams.delete("byteend");
              playUrl = u.toString();
            } catch {
              playUrl = raw;
            }
            if (!bestVideo) bestVideo = videos[0] || null;
          }
        }
        const mStory = location.pathname.match(/^\/stories\/([^/]+)/);
        const mReel = location.pathname.match(/\/(?:reel|reels|p)\/([A-Za-z0-9_-]+)/);
        const id = (mReel && mReel[1]) || (mStory && `story_${mStory[1]}_${Date.now()}`) || String(Date.now());
        const uploader = (mStory && mStory[1])
          || (document.querySelector('header a[href^="/"]')?.getAttribute("href") || "").replace(/\//g, "")
          || plat;
        const titleEl = document.querySelector("h1") || document.querySelector("article span[dir='auto']");
        const title = (titleEl && titleEl.innerText ? titleEl.innerText.trim() : "")
          || document.title.replace(/\s*[•|·]\s*(Instagram|Facebook).*$/i, "").trim()
          || `${plat} ${uploader}`;

        return {
          hasVideo: videos.length > 0,
          data: {
            id,
            platform: plat,
            title: title.slice(0, 200),
            uploader,
            duration_secs: bestVideo && bestVideo.duration && isFinite(bestVideo.duration) ? bestVideo.duration : null,
            width: bestVideo && bestVideo.videoWidth ? bestVideo.videoWidth : null,
            height: bestVideo && bestVideo.videoHeight ? bestVideo.videoHeight : null,
            thumbnail: (bestVideo && bestVideo.poster) || null,
            play_url: playUrl || ""
          }
        };
      }
    });

    const extracted = results && results[0] && results[0].result;
    if (!extracted || !extracted.data) {
      return { ok: false, reason: null };
    }

    if (!extracted.data.play_url) {
      if (!extracted.hasVideo) {
        return {
          ok: false,
          reason: "Story / bài viết này chỉ là ảnh (không có thẻ <video>), nên không có video để reup."
        };
      }
      const bg = await chrome.runtime.sendMessage({ type: "GET_TAB_MEDIA", tabId: tab.id });
      const items = (bg && bg.items) || [];
      const videoItems = items.filter(i => i.kind === "video");
      videoItems.sort((a, b) => (b.bitrate || 0) - (a.bitrate || 0) || (b.ts || 0) - (a.ts || 0));
      const vid = videoItems[0];
      const aud = [...items].reverse().find(i => i.kind === "audio");
      if (vid && vid.url) {
        extracted.data.play_url = vid.url;
        if (aud && aud.url) extracted.data.audio_url = aud.url;
      } else if (aud && aud.url) {
        return {
          ok: false,
          reason: "Story này là ảnh ghép nhạc (chỉ bắt được luồng audio, không có luồng video), nên không có video để reup."
        };
      }
    }

    if (!extracted.data.play_url) {
      return {
        ok: false,
        reason: "Chưa bắt được luồng MP4 trên tab này. Hãy reload lại tab Story (F5) rồi bấm thử lại."
      };
    }

    const res = await fetch(`${API_BASE}/api/douyin/cache`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url, ...extracted.data })
    });
    return { ok: res.ok, reason: null };
  } catch {
    return { ok: false, reason: null };
  }
}

async function syncDomainCookies(domainQuery, apiEndpoint) {
  if (!chrome.cookies || !chrome.cookies.getAll) return false;
  try {
    const cookies = await chrome.cookies.getAll({ domain: domainQuery });
    if (!cookies || !cookies.length) return false;
    const lines = ["# Netscape HTTP Cookie File"];
    for (const c of cookies) {
      const domain = c.domain.startsWith(".") ? c.domain : `.${c.domain}`;
      const includeSub = domain.startsWith(".") ? "TRUE" : "FALSE";
      const path = c.path || "/";
      const secure = c.secure ? "TRUE" : "FALSE";
      const expiry = c.expirationDate ? Math.floor(c.expirationDate) : 0;
      lines.push(`${domain}\t${includeSub}\t${path}\t${secure}\t${expiry}\t${c.name}\t${c.value}`);
    }
    const res = await fetch(`${API_BASE}${apiEndpoint}`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ content: lines.join("\n") + "\n" })
    });
    return res.ok;
  } catch {
    return false;
  }
}

async function syncDouyinCookies() {
  return syncDomainCookies("douyin.com", "/api/cookies/douyin");
}

async function syncInstagramCookies() {
  return syncDomainCookies("instagram.com", "/api/cookies/instagram");
}

async function syncFacebookCookies() {
  return syncDomainCookies("facebook.com", "/api/cookies/facebook");
}

async function init() {
  // Lấy URL tab đang mở
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (tab && tab.url && tab.url.startsWith("http")) {
      urlInput.value = tab.url;
    }
  } catch (e) {
    console.error(e);
  }

  // Kiểm tra server local & tải danh sách Fanpage
  try {
    const res = await fetchWithTimeoutAndRetry(`${API_BASE}/api/status`, {}, 2, 5000);
    const data = await res.json();
    syncDouyinCookies();
    syncInstagramCookies();
    syncFacebookCookies();
    await loadPages();
    if (!allPages.length) {
      if (data.page_name) {
        statusText.textContent = `Fanpage: ${data.page_name}`;
        statusText.className = "status ok";
      } else {
        statusText.textContent = data.auth_error || "Chưa kết nối Fanpage";
        statusText.className = "status err";
      }
    }
  } catch (e) {
    statusText.textContent = "Chưa bật server (chạy: fb-reup ui)";
    statusText.className = "status err";
    pageSelect.innerHTML = `<option value="">Không kết nối được server</option>`;
  }
}

analyzeBtn.addEventListener("click", async () => {
  const url = urlInput.value.trim();
  if (!url) return showMsg("Vui lòng nhập hoặc mở tab có link video.", true);

  clearMsg();
  analyzeBtn.disabled = true;
  analyzeBtn.textContent = "Đang phân tích...";
  try {
    const lowerUrl = url.toLowerCase();
    if (lowerUrl.includes("douyin.com")) {
      await syncDouyinCookies();
      await extractAndCacheDouyinFromTab(url);
    } else if (lowerUrl.includes("instagram.com")) {
      await syncInstagramCookies();
    } else if (lowerUrl.includes("facebook.com")) {
      await syncFacebookCookies();
    }
    let res = await fetch(`${API_BASE}/api/analyze`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url })
    });
    let data = await res.json();
    const fallbackPlat = lowerUrl.includes("instagram.com") ? "Instagram" : (lowerUrl.includes("facebook.com") ? "Facebook" : null);
    if (!res.ok && fallbackPlat) {
      analyzeBtn.textContent = "Thử lấy trực tiếp từ tab...";
      const fbRes = await extractAndCacheFromTab(url, fallbackPlat);
      if (fbRes.ok) {
        res = await fetch(`${API_BASE}/api/analyze`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({ url })
        });
        data = await res.json();
      } else if (fbRes.reason) {
        throw new Error(fbRes.reason);
      }
    }
    if (!res.ok) throw new Error(data.error || "Phân tích thất bại");

    const dashUrl = new URL(API_BASE);
    dashUrl.searchParams.set("analyze_url", url);
    if (selectedPageId) dashUrl.searchParams.set("page_id", selectedPageId);
    await openOrFocusDashboard(dashUrl.toString(), true);
    window.close();
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    analyzeBtn.disabled = false;
    analyzeBtn.textContent = "Phân tích link";
  }
});

quickNowBtn.addEventListener("click", async () => {
  const url = urlInput.value.trim();
  if (!url) return showMsg("Vui lòng nhập hoặc mở tab có link video.", true);

  clearMsg();
  quickNowBtn.disabled = true;
  quickNowBtn.textContent = "Đang gửi...";
  try {
    const lowerUrl = url.toLowerCase();
    if (lowerUrl.includes("douyin.com")) {
      await syncDouyinCookies();
      await extractAndCacheDouyinFromTab(url);
    } else if (lowerUrl.includes("instagram.com")) {
      await syncInstagramCookies();
    } else if (lowerUrl.includes("facebook.com")) {
      await syncFacebookCookies();
    }
    let res = await fetch(`${API_BASE}/api/jobs`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        url,
        at: "now",
        page_id: selectedPageId || null,
        insert_logo: document.getElementById("insertLogoChk")?.checked ?? true
      })
    });
    let data = await res.json();
    const fallbackPlat = lowerUrl.includes("instagram.com") ? "Instagram" : (lowerUrl.includes("facebook.com") ? "Facebook" : null);
    if (!res.ok && fallbackPlat) {
      quickNowBtn.textContent = "Thử lấy trực tiếp từ tab...";
      const fbRes = await extractAndCacheFromTab(url, fallbackPlat);
      if (fbRes.ok) {
        res = await fetch(`${API_BASE}/api/jobs`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify({
            url,
            at: "now",
            page_id: selectedPageId || null,
            insert_logo: document.getElementById("insertLogoChk")?.checked ?? true
          })
        });
        data = await res.json();
      } else if (fbRes.reason) {
        throw new Error(fbRes.reason);
      }
    }
    if (!res.ok) throw new Error(data.error || "Không thể đăng");

    showMsg(`Đã tạo job #${data.id} và đang tải/đăng ngay lên Fanpage!`);
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    quickNowBtn.disabled = false;
    quickNowBtn.textContent = "Reup ngay";
  }
});

addBtn.addEventListener("click", async () => {
  const url = urlInput.value.trim();
  const title = titleInput.value.trim();
  const caption = captionInput.value;
  const post_type = postType.value;
  let at = null;
  if (schedMode.value === "now") at = "now";
  if (schedMode.value === "download_only") at = "download_only";
  if (schedMode.value === "custom") {
    at = customInput.value.trim();
    if (!at) return showMsg("Vui lòng nhập giờ đăng.", true);
  }

  clearMsg();
  addBtn.disabled = true;
  try {
    const res = await fetch(`${API_BASE}/api/jobs`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({
        url,
        title,
        caption,
        at,
        post_type,
        page_id: selectedPageId || null,
        insert_logo: document.getElementById("insertLogoChk")?.checked ?? true
      })
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Không thể thêm job");

    showMsg(`Đã thêm job #${data.id} (Lịch: ${data.scheduled_local})`);
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    addBtn.disabled = false;
  }
});

scanTabBtn.addEventListener("click", async () => {
  clearMsg();
  scanTabBtn.disabled = true;
  scanTabBtn.textContent = "Đang cuộn trang quét tất cả Reels (chờ chút)...";
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab || !tab.id) throw new Error("Không tìm thấy tab đang mở.");

    const results = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: async () => {
        const map = new Map();
        const isDouyin = location.hostname.includes("douyin.com");
        const collect = () => {
          const root = (isDouyin && (
            document.querySelector('[data-e2e="user-post-list"]') ||
            document.querySelector('[data-e2e="user-like-list"]') ||
            document.querySelector('[data-e2e="scroll-list"]') ||
            document.querySelector("main")
          )) || document.querySelector('[role="main"]') || document.querySelector("main") || document;
          root.querySelectorAll("a[href]").forEach((a) => {
            const href = a.href || "";
            let clean = null;

            const fbReel = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/reel\/(\d+)/);
            const fbVideo = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/[^/]+\/videos\/(\d+)/);
            const fbWatch = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/watch\/?\?v=(\d+)/);
            const igReel = href.match(/https?:\/\/(?:www\.|m\.)?instagram\.com\/(?:[^/?#]+\/)?(?:reel|reels|p)\/([A-Za-z0-9_-]+)/);
            const ttVideo = href.match(/https?:\/\/(?:www\.)?tiktok\.com\/@[^/]+\/video\/(\d+)/);
            const dyVideo = href.match(/https?:\/\/(?:www\.)?(?:douyin\.com|iesdouyin\.com)\/(?:share\/)?video\/(\d+)/);
            const dyModal = href.match(/https?:\/\/(?:www\.)?douyin\.com\/[^#]*[?&]modal_id=(\d+)/);
            const ytShort = href.match(/https?:\/\/(?:www\.)?youtube\.com\/shorts\/([A-Za-z0-9_-]+)/);
            const ytWatch = href.match(/https?:\/\/(?:www\.)?youtube\.com\/watch\?v=([A-Za-z0-9_-]+)/);

            if (fbReel) clean = `https://www.facebook.com/reel/${fbReel[1]}`;
            else if (fbVideo) clean = `https://www.facebook.com/watch/?v=${fbVideo[1]}`;
            else if (fbWatch) clean = `https://www.facebook.com/watch/?v=${fbWatch[1]}`;
            else if (igReel) clean = `https://www.instagram.com/reel/${igReel[1]}/`;
            else if (ttVideo) clean = `https://www.tiktok.com/@user/video/${ttVideo[1]}`;
            else if (dyVideo) clean = `https://www.douyin.com/video/${dyVideo[1]}`;
            else if (dyModal) clean = `https://www.douyin.com/video/${dyModal[1]}`;
            else if (ytShort) clean = `https://www.youtube.com/shorts/${ytShort[1]}`;
            else if (ytWatch) clean = `https://www.youtube.com/watch?v=${ytWatch[1]}`;

            if (!clean || map.has(clean)) return;

            const img = a.querySelector("img") || a.closest("div")?.querySelector("img");
            const thumb = img && img.src && img.src.startsWith("http") ? img.src : null;
            const label = (a.getAttribute("aria-label") || a.innerText || "").trim().replace(/\s+/g, " ");
            map.set(clean, {
              url: clean,
              title: label.slice(0, 120) || null,
              thumbnail: thumb
            });
          });
        };

        collect();
        let noNewCount = 0;
        for (let i = 0; i < 30; i++) {
          const prevSize = map.size;
          const scrollH = Math.max(document.body.scrollHeight, document.documentElement.scrollHeight);
          window.scrollTo(0, scrollH);
          await new Promise((r) => setTimeout(r, 1500));
          collect();
          if (map.size === prevSize) {
            noNewCount++;
            if (noNewCount >= 2) break;
          } else {
            noNewCount = 0;
          }
        }
        window.scrollTo(0, 0);
        return Array.from(map.values());
      }
    });

    const found = (results && results[0] && results[0].result) || [];
    if (!found.length) {
      throw new Error("Không tìm thấy link Reel/Video nào trên trang. Hãy cuộn trang xuống để tải thêm rồi thử lại.");
    }

    if (tab.url && tab.url.includes("instagram.com")) {
      await syncInstagramCookies();
    }
    if (tab.url && tab.url.includes("douyin.com")) {
      scanTabBtn.textContent = `Đang lấy link tải Douyin (${found.length} video)...`;
      const douyinUrls = found.map((f) => f.url);
      const resolveRes = await chrome.scripting.executeScript({
        target: { tabId: tab.id },
        world: "MAIN",
        args: [douyinUrls],
        func: async (urls) => {
          const out = [];
          const batchSize = 5;
          for (let i = 0; i < urls.length; i += batchSize) {
            const slice = urls.slice(i, i + batchSize);
            const resolved = await Promise.all(
              slice.map(async (u) => {
                const m = u.match(/\/video\/(\d+)/);
                if (!m) return null;
                const id = m[1];
                try {
                  const apiUrl = `/aweme/v1/web/aweme/detail/?aweme_id=${encodeURIComponent(id)}&device_platform=webapp&aid=6383&channel=channel_pc_web&pc_client_type=1&version_code=290100&version_name=29.1.0`;
                  const r = await fetch(apiUrl, { credentials: "include" });
                  if (!r.ok) return null;
                  const j = await r.json();
                  const d = j && j.aweme_detail;
                  if (!d || !d.video) return null;
                  const playList = (d.video.play_addr && d.video.play_addr.url_list)
                    || (d.video.bit_rate && d.video.bit_rate[0] && d.video.bit_rate[0].play_addr && d.video.bit_rate[0].play_addr.url_list)
                    || [];
                  const playUrl = playList.find((x) => x && x.startsWith("http")) || "";
                  if (!playUrl) return null;
                  const coverList = (d.video.cover && d.video.cover.url_list) || [];
                  return {
                    url: u,
                    id: d.aweme_id || id,
                    title: d.desc || "",
                    uploader: (d.author && d.author.nickname) || "Douyin",
                    duration_secs: d.video.duration ? d.video.duration / 1000 : null,
                    width: d.video.width || null,
                    height: d.video.height || null,
                    thumbnail: coverList[0] || null,
                    play_url: playUrl
                  };
                } catch (_) {
                  return null;
                }
              })
            );
            for (const item of resolved) {
              if (item) out.push(item);
            }
            if (i + batchSize < urls.length) {
              await new Promise((r) => setTimeout(r, 120));
            }
          }
          return out;
        }
      });

      const resolvedItems = (resolveRes && resolveRes[0] && resolveRes[0].result) || [];
      if (resolvedItems.length) {
        await fetch(`${API_BASE}/api/douyin/cache-batch`, {
          method: "POST",
          headers: { "Content-Type": "application/json" },
          body: JSON.stringify(resolvedItems)
        });
      }
    }

    const res = await fetch(`${API_BASE}/api/import-links`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ items: found, page_id: selectedPageId || null })
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Không thể chuyển sang Dashboard");

    if (data.count === 0) {
      throw new Error(`Tìm thấy ${found.length} link nhưng tất cả đều đã đăng/có trên Page rồi!`);
    }

    await openOrFocusDashboard(`${API_BASE}/?import=${encodeURIComponent(data.import_id)}`, true);
    window.close();
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    scanTabBtn.disabled = false;
    scanTabBtn.textContent = "Quét tất cả Reels/Video đang mở trên tab này";
  }
});

init();
