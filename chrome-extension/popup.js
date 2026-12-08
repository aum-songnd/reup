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
  msgBox.className = "msg";
  msgBox.textContent = "";
}

document.getElementById("openDashBtn").addEventListener("click", () => {
  chrome.tabs.create({ url: API_BASE });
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
  const res = await fetch(`${API_BASE}/api/pages`);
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
    const res = await fetch(`${API_BASE}/api/status`);
    const data = await res.json();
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
    const res = await fetch(`${API_BASE}/api/analyze`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url })
    });
    const data = await res.json();
    if (!res.ok) throw new Error(data.error || "Phân tích thất bại");

    metaBox.textContent = `${data.platform} • ${data.uploader} • ${data.duration_text} • ${data.resolution_text} (${data.size_text})`;
    metaBox.classList.add("active");
    titleInput.value = data.title;
    captionInput.value = data.suggested_caption;
    postType.value = data.recommended_post_type || "auto";
    previewBox.classList.add("active");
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
    const res = await fetch(`${API_BASE}/api/jobs`, {
      method: "POST",
      headers: { "Content-Type": "application/json" },
      body: JSON.stringify({ url, at: "now", page_id: selectedPageId || null })
    });
    const data = await res.json();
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
      body: JSON.stringify({ url, title, caption, at, post_type, page_id: selectedPageId || null })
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
        const collect = () => {
          const root = document.querySelector('[role="main"]') || document;
          root.querySelectorAll("a[href]").forEach((a) => {
            const href = a.href || "";
            let clean = null;

            const fbReel = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/reel\/(\d+)/);
            const fbVideo = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/[^/]+\/videos\/(\d+)/);
            const fbWatch = href.match(/https?:\/\/(?:www\.|m\.)?facebook\.com\/watch\/?\?v=(\d+)/);
            const igReel = href.match(/https?:\/\/(?:www\.)?instagram\.com\/(?:reel|reels|p)\/([A-Za-z0-9_-]+)/);
            const ttVideo = href.match(/https?:\/\/(?:www\.)?tiktok\.com\/@[^/]+\/video\/(\d+)/);
            const ytShort = href.match(/https?:\/\/(?:www\.)?youtube\.com\/shorts\/([A-Za-z0-9_-]+)/);
            const ytWatch = href.match(/https?:\/\/(?:www\.)?youtube\.com\/watch\?v=([A-Za-z0-9_-]+)/);

            if (fbReel) clean = `https://www.facebook.com/reel/${fbReel[1]}`;
            else if (fbVideo) clean = `https://www.facebook.com/watch/?v=${fbVideo[1]}`;
            else if (fbWatch) clean = `https://www.facebook.com/watch/?v=${fbWatch[1]}`;
            else if (igReel) clean = `https://www.instagram.com/reel/${igReel[1]}/`;
            else if (ttVideo) clean = `https://www.tiktok.com/@user/video/${ttVideo[1]}`;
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

    chrome.tabs.create({ url: `${API_BASE}/?import=${encodeURIComponent(data.import_id)}` });
    window.close();
  } catch (e) {
    showMsg(e.message, true);
  } finally {
    scanTabBtn.disabled = false;
    scanTabBtn.textContent = "Quét tất cả Reels/Video đang mở trên tab này";
  }
});

init();
