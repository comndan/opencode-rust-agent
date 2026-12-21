import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const messages = document.getElementById("messages");
const form = document.getElementById("composer");
const input = document.getElementById("message-input");
const probeStatus = document.getElementById("probe-status");
const probeBtn = document.getElementById("probe-btn");
const probeLog = document.getElementById("probe-log");
const setupLog = document.getElementById("setup-log");

function addBubble(text, { mine = false } = {}) {
  const bubble = document.createElement("div");
  bubble.className = "bubble" + (mine ? " mine" : "");
  bubble.textContent = text;
  messages.appendChild(bubble);
  messages.scrollTop = messages.scrollHeight;
  return bubble;
}

function appendSetupLine(line) {
  // Arabic progress stays in its RTL container (#setup-log); the LTR
  // command-output block is reserved for the probe's own output only.
  setupLog.hidden = false;
  const row = document.createElement("div");
  row.textContent = line;
  setupLog.appendChild(row);
  setupLog.scrollTop = setupLog.scrollHeight;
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
  appendSetupLine(String(event.payload));
});

probeBtn.addEventListener("click", async () => {
  probeBtn.disabled = true;
  probeBtn.textContent = "جارٍ العمل... أول مرة قد يستغرق التنزيل وقتاً حسب الشبكة";
  probeLog.hidden = true;
  probeLog.textContent = "";
  setupLog.hidden = false;
  setupLog.textContent = "";
  let errorText = null;
  try {
    const output = await invoke("setup_and_probe");
    // The fixed probe result is shown in exactly ONE place: the LTR
    // command-output block (#probe-log). No duplicate chat bubble.
    probeLog.textContent = output;
    probeLog.hidden = false;
  } catch (error) {
    errorText = String(error);
  } finally {
    probeBtn.disabled = false;
    await refreshStatus();
    if (errorText !== null) {
      // Keep the error visible in the RTL status line; refreshStatus above
      // intentionally does not overwrite a failed run.
      probeStatus.textContent = "خطأ: " + errorText;
    }
  }
});

refreshStatus();
