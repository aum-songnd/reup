const API_BASE = "http://127.0.0.1:3000";

const statusText = document.getElementById("statusText");
const urlInput = document.getElementById("urlInput");
const analyzeBtn = document.getElementById("analyzeBtn");
const quickNowBtn = document.getElementById("quickNowBtn");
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

init();
