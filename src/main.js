import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

const messages = document.getElementById("messages");
const form = document.getElementById("composer");
const input = document.getElementById("message-input");
const sendBtn = document.getElementById("send");
const probeStatus = document.getElementById("probe-status");
const probeBtn = document.getElementById("probe-btn");
const probeLog = document.getElementById("probe-log");
const commandForm = document.getElementById("command-form");
const commandInput = document.getElementById("command-input");
const commandRunBtn = document.getElementById("command-run");
const commandLog = document.getElementById("command-log");
const commandStatus = document.getElementById("command-status");
const setupLog = document.getElementById("setup-log");

let chatRunning = false;

// When a neighbouring panel grows/shrinks later (chat bubbles, command
// output), the output blocks resize too; keep their tails ([exit=N] on
// the last line) pinned into view instead of stranding scrollTop.
const pinOutputToTail = (el) => {
  if (!el.hidden && el.textContent) el.scrollTop = el.scrollHeight;
};
const outputResizer = new ResizeObserver((entries) => {
  for (const entry of entries) pinOutputToTail(entry.target);
});
outputResizer.observe(probeLog);
outputResizer.observe(commandLog);

function addBubble(text, { mine = false, assistant = false, error = false, running = false } = {}) {
  const bubble = document.createElement("div");
  bubble.className =
    "bubble" +
    (mine ? " mine" : "") +
    (assistant ? " assistant" : "") +
    (error ? " error" : "") +
    (running ? " running" : "");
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

function refreshSendState() {
  sendBtn.disabled = chatRunning || !input.value.trim();
}

input.addEventListener("input", refreshSendState);

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (chatRunning) return;
  const text = input.value.trim();
  if (!text) return;
  addBubble(text, { mine: true });
  input.value = "";
  // One running bubble, in place: it becomes the assistant reply on
  // success or the error bubble on failure (never duplicated).
  const statusBubble = addBubble("جارٍ انتظار رد OpenCode الحقيقي داخل بيئة لينكس...", {
    assistant: true,
    running: true,
  });
  chatRunning = true;
  input.disabled = true;
  refreshSendState();
  try {
    const reply = await invoke("chat_send", { text });
    statusBubble.classList.remove("running");
    statusBubble.textContent = reply.text;
  } catch (error) {
    statusBubble.classList.remove("running");
    statusBubble.classList.remove("assistant");
    statusBubble.classList.add("error");
    statusBubble.textContent = "خطأ: " + String(error);
  } finally {
    chatRunning = false;
    input.disabled = false;
    refreshSendState();
    input.focus();
    messages.scrollTop = messages.scrollHeight;
  }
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
    probeLog.scrollTop = probeLog.scrollHeight;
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

// Phase 5 free Linux commands: a separate one-shot path from chat.
// The command goes to the guest shell inside proot only; its result is
// shown exactly once in the LTR #command-log block and never creates
// chat bubbles or touches the OpenCode session.
let commandRunning = false;

function refreshCommandState() {
  commandRunBtn.disabled = commandRunning || !commandInput.value.trim();
}

commandInput.addEventListener("input", refreshCommandState);

commandForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (commandRunning) return;
  const command = commandInput.value.trim();
  if (!command) return;
  commandInput.value = "";
  commandRunning = true;
  commandInput.disabled = true;
  commandLog.hidden = true;
  commandLog.textContent = "";
  commandStatus.hidden = false;
  commandStatus.textContent = "جارٍ تنفيذ الأمر داخل بيئة Linux...";
  refreshCommandState();
  try {
    const output = await invoke("linux_command", { command });
    commandLog.textContent = output;
    commandLog.hidden = false;
    commandLog.scrollTop = commandLog.scrollHeight;
    commandStatus.hidden = true;
    commandStatus.textContent = "";
  } catch (error) {
    commandStatus.textContent = "خطأ: " + String(error);
  } finally {
    commandRunning = false;
    commandInput.disabled = false;
    refreshCommandState();
    commandInput.focus();
  }
});

refreshSendState();
refreshCommandState();
refreshStatus();
