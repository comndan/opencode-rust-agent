import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const messages = document.getElementById("messages");
const form = document.getElementById("composer");
const input = document.getElementById("message-input");
const probeStatus = document.getElementById("probe-status");
const probeBtn = document.getElementById("probe-btn");
const probeLog = document.getElementById("probe-log");

function addBubble(text, { mine = false, output = false } = {}) {
  const bubble = document.createElement("div");
  bubble.className = "bubble" + (mine ? " mine" : "") + (output ? " output" : "");
  bubble.textContent = text;
  messages.appendChild(bubble);
  messages.scrollTop = messages.scrollHeight;
  return bubble;
}

form.addEventListener("submit", (event) => {
  event.preventDefault();
  const text = input.value.trim();
  if (!text) return;
  addBubble(text, { mine: true });
  input.value = "";
  input.focus();
});

async function refreshStatus() {
  try {
    const status = await invoke("probe_status");
    probeStatus.textContent = status.detail;
    probeBtn.textContent = status.installed
      ? "تشغيل فحص OpenCode"
      : "إعداد لينكس وتشغيل فحص OpenCode";
  } catch (error) {
    probeStatus.textContent = "تعذّر التحقق من حالة البيئة: " + error;
  }
}

listen("setup://progress", (event) => {
  probeLog.hidden = false;
  probeLog.textContent += event.payload + "\n";
  probeLog.scrollTop = probeLog.scrollHeight;
});

probeBtn.addEventListener("click", async () => {
  probeBtn.disabled = true;
  probeBtn.textContent = "جارٍ العمل... أول مرة قد يستغرق التنزيل وقتاً حسب الشبكة";
  probeLog.hidden = false;
  probeLog.textContent = "";
  try {
    const output = await invoke("setup_and_probe");
    probeLog.textContent += "\n--- نتيجة الفحص ---\n" + output + "\n";
    addBubble(output, { output: true });
  } catch (error) {
    probeLog.textContent += "\n--- خطأ ---\n" + error + "\n";
    addBubble("خطأ: " + error);
  } finally {
    probeBtn.disabled = false;
    await refreshStatus();
  }
});

refreshStatus();
