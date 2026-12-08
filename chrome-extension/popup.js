const API_BASE = "http://127.0.0.1:3000";

const statusText = document.getElementById("statusText");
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

  // Kiểm tra server local
  try {
    const res = await fetch(`${API_BASE}/api/status`);
    const data = await res.json();
    if (data.page_name) {
      statusText.textContent = `Fanpage: ${data.page_name}`;
      statusText.className = "status ok";
    } else {
      statusText.textContent = data.auth_error || "Chưa kết nối Fanpage";
      statusText.className = "status err";
    }
  } catch (e) {
    statusText.textContent = "Chưa bật server (chạy: fb-reup ui)";
    statusText.className = "status err";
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
      body: JSON.stringify({ url, at: "now" })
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
      body: JSON.stringify({ url, title, caption, at, post_type })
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
  scanTabBtn.textContent = "Đang quét trên trang...";
  try {
    const [tab] = await chrome.tabs.query({ active: true, currentWindow: true });
    if (!tab || !tab.id) throw new Error("Không tìm thấy tab đang mở.");

    const results = await chrome.scripting.executeScript({
      target: { tabId: tab.id },
      func: async () => {
        // Tự động cuộn xuống vài lần để nạp hết video/reels đang có trên trang
        let lastHeight = 0;
        for (let i = 0; i < 6; i++) {
          const h = document.body.scrollHeight;
          if (i > 0 && h === lastHeight) break;
          lastHeight = h;
          window.scrollTo(0, h);
          await new Promise((r) => setTimeout(r, 800));
        }
        window.scrollTo(0, 0);

        const map = new Map();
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
      body: JSON.stringify({ items: found })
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
