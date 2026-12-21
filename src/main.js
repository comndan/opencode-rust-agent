import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";

// ---------- element refs ----------
const $ = (id) => document.getElementById(id);
const messagesEl = $("messages");
const form = $("composer");
const input = $("message-input");
const sendBtn = $("send");
const envPill = $("env-pill");
const probeStatus = $("probe-status");
const probeBtn = $("probe-btn");
const probeLog = $("probe-log");
const setupLog = $("setup-log");
const terminalLog = $("terminal-log");
const terminalHint = $("terminal-hint");
const terminalForm = $("terminal-form");
const terminalInput = $("terminal-input");
const terminalRunBtn = $("terminal-run");
const terminalRestartBtn = $("terminal-restart");
const terminalState = $("terminal-state");
const terminalError = $("terminal-error");
const drawerEl = $("drawer");
const drawerBackdrop = $("drawer-backdrop");
const drawerBtn = $("drawer-btn");
const screenTitle = $("screen-title");
const screenSubtitle = $("screen-subtitle");
const settingsRootEl = $("settings-root");
const settingsScrollEl = $("settings-scroll");

// ---------- icons (inline SVG; no emoji, no external assets) ----------
const ICONS = {
  thinking:
    '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M9 18h6M10 21h4M12 3a6 6 0 0 0-3.6 10.8c.7.6 1.1 1.2 1.1 2.2h5c0-1 .4-1.6 1.1-2.2A6 6 0 0 0 12 3z"/></svg>',
  terminal:
    '<svg viewBox="0 0 24 24" aria-hidden="true"><rect x="3" y="4" width="18" height="16" rx="2"/><path d="M7 9l3 3-3 3M12 15h5"/></svg>',
  retry:
    '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M20 12a8 8 0 1 1-2.3-5.6M20 3v5h-5"/></svg>',
  tool:
    '<svg viewBox="0 0 24 24" aria-hidden="true"><path d="M14.5 6.5a4 4 0 0 1 5.4-3.8l-2.6 2.6 2 2 2.6-2.6a4 4 0 0 1-5.1 5L8 18.5a2.1 2.1 0 0 1-3-3l8.8-8.8c.3-.3.6-.4.7-.2z"/></svg>',
};
function iconFor(kind) {
  if (kind === "thinking") return ICONS.thinking;
  if (kind === "retry") return ICONS.retry;
  if (kind === "tool") return ICONS.tool;
  return ICONS.terminal;
}

function formatDuration(ms) {
  if (typeof ms !== "number" || !Number.isFinite(ms)) return "";
  const totalSec = ms / 1000;
  if (totalSec < 60) {
    const v = totalSec >= 10 ? Math.round(totalSec) : Math.round(totalSec * 10) / 10;
    return `${v} ثانية`;
  }
  const m = Math.floor(totalSec / 60);
  const s = Math.round(totalSec - m * 60);
  return s > 0 ? `${m} دقيقة و${s} ثانية` : `${m} دقيقة`;
}

// ---------- navigation: exactly one screen visible ----------
const SCREENS = {
  chat: {
    title: "المحادثة",
    subtitle: "مرحلة 6 — OpenCode الحقيقي داخل Linux معزول، بلا روت هاتف",
    drawer: "chat",
  },
  tools: {
    title: "الأدوات",
    subtitle: "طرفية Linux وفحص البيئة — أدوات جديدة تُضاف هنا لاحقاً",
    drawer: "tools",
  },
  terminal: {
    title: "الطرفية",
    subtitle: "جلسة Linux دائمة داخل التطبيق — cd والمتغيرات تستمر",
    drawer: "tools",
  },
  probe: {
    title: "فحص البيئة",
    subtitle: "إعداد لينكس وتشغيل فحص OpenCode الحقيقي",
    drawer: "tools",
  },
  settings: {
    title: "الإعدادات",
    subtitle: "مرحلة 6ب — أقسام الإعدادات كمجلدات، وكل قسم في صفحته الخاصة",
    drawer: "settings",
  },
};
let currentScreen = "chat";

function showScreen(name) {
  currentScreen = name;
  document.querySelectorAll("[data-panel]").forEach((panel) => {
    panel.hidden = panel.dataset.panel !== name;
  });
  const meta = SCREENS[name] || SCREENS.chat;
  screenTitle.textContent = meta.title;
  screenSubtitle.textContent = meta.subtitle;
  document.querySelectorAll(".drawer-item[data-nav]").forEach((item) => {
    item.classList.toggle("selected", item.dataset.nav === meta.drawer);
  });
  closeDrawer();
  if (name === "settings") showSettingsRoot();
  if (name === "chat") messagesEl.scrollTop = messagesEl.scrollHeight;
  if (name === "terminal") terminalLog.scrollTop = terminalLog.scrollHeight;
}

const SETTINGS_PAGE_SUBTITLES = {
  agents: "الإعدادات — الوكلاء وسياسة الموافقة",
  providers: "الإعدادات — المزودون بلا مفتاح مضمّن",
  opencode: "الإعدادات — OpenCode وحالته وإصداره",
  linux: "الإعدادات — بيئة Linux وحجمها وحزمها",
  chat: "الإعدادات — المحادثة والبيانات",
  app: "الإعدادات — التطبيق والأذونات وحجم النص",
};

function showSettingsRoot() {
  if (!settingsRootEl) return;
  settingsRootEl.hidden = false;
  document.querySelectorAll(".settings-page").forEach((page) => {
    page.hidden = true;
  });
  if (currentScreen === "settings") {
    screenTitle.textContent = SCREENS.settings.title;
    screenSubtitle.textContent = SCREENS.settings.subtitle;
    settingsScrollEl.scrollTop = 0;
  }
}

function openSettingsSection(name) {
  const page = document.querySelector(`[data-settings-page="${name}"]`);
  if (!page || !settingsRootEl) return;
  settingsRootEl.hidden = true;
  document.querySelectorAll(".settings-page").forEach((entry) => {
    entry.hidden = entry !== page;
  });
  screenTitle.textContent = SCREENS.settings.title;
  screenSubtitle.textContent = SETTINGS_PAGE_SUBTITLES[name] || SCREENS.settings.subtitle;
  settingsScrollEl.scrollTop = 0;
}

document.querySelectorAll("[data-settings-open]").forEach((btn) => {
  btn.addEventListener("click", () => openSettingsSection(btn.dataset.settingsOpen));
});
document.querySelectorAll("[data-settings-back]").forEach((btn) => {
  btn.addEventListener("click", showSettingsRoot);
});

function openDrawer() {
  drawerEl.hidden = false;
  drawerBackdrop.hidden = false;
  drawerBtn.setAttribute("aria-expanded", "true");
}
function closeDrawer() {
  drawerEl.hidden = true;
  drawerBackdrop.hidden = true;
  drawerBtn.setAttribute("aria-expanded", "false");
}
drawerBtn.addEventListener("click", openDrawer);
$("drawer-close").addEventListener("click", closeDrawer);
drawerBackdrop.addEventListener("click", closeDrawer);
document.addEventListener("keydown", (e) => {
  if (e.key === "Escape") closeDrawer();
});
document.querySelectorAll(".drawer-item[data-nav]").forEach((item) => {
  item.addEventListener("click", () => showScreen(item.dataset.nav));
});
$("tool-terminal").addEventListener("click", () => {
  showScreen("terminal");
  terminalInput.focus();
});
$("tool-probe").addEventListener("click", () => showScreen("probe"));

// ---------- chat ----------
let chatRunning = false;

function refreshSendState() {
  sendBtn.disabled = chatRunning || !input.value.trim();
}
input.addEventListener("input", refreshSendState);

function addUserBubble(text) {
  const bubble = document.createElement("div");
  bubble.className = "bubble mine";
  bubble.textContent = text;
  messagesEl.appendChild(bubble);
  messagesEl.scrollTop = messagesEl.scrollHeight;
  return bubble;
}

function activityRow(activity) {
  const row = document.createElement("div");
  row.className = "activity-row";
  const iconCell = document.createElement("span");
  iconCell.className = "activity-icon";
  iconCell.innerHTML = `<span class="icon-box">${iconFor(activity.kind)}</span>`;
  const main = document.createElement("span");
  main.className = "activity-main";
  const label = document.createElement("span");
  label.className = "activity-label";
  label.textContent = activity.label || "";
  main.appendChild(label);
  if (activity.detail) {
    const detail = document.createElement("div");
    detail.className = "activity-detail";
    detail.textContent = activity.detail;
    main.appendChild(detail);
  }
  row.append(iconCell, main);
  if (typeof activity.duration_ms === "number") {
    const dur = document.createElement("span");
    dur.className = "activity-duration";
    dur.textContent = formatDuration(activity.duration_ms);
    row.appendChild(dur);
  }
  return row;
}

// Consecutive tool steps collapse into one group row (e.g.
// "شغّل 2 من الأوامر") expandable to the individual steps, mirroring
// the Lite activity timeline. Thinking/retry steps stay single rows.
function renderActivities(host, activities) {
  host.textContent = "";
  if (!Array.isArray(activities) || activities.length === 0) return;
  const timeline = document.createElement("div");
  timeline.className = "activity-timeline";
  let i = 0;
  while (i < activities.length) {
    const act = activities[i];
    if (act.kind === "tool") {
      const group = [];
      while (i < activities.length && activities[i].kind === "tool") {
        group.push(activities[i]);
        i += 1;
      }
      if (group.length === 1) {
        timeline.appendChild(activityRow(group[0]));
      } else {
        const details = document.createElement("details");
        details.className = "activity-group";
        const summary = document.createElement("summary");
        const iconCell = document.createElement("span");
        iconCell.className = "activity-icon";
        iconCell.innerHTML = `<span class="icon-box">${ICONS.terminal}</span>`;
        const main = document.createElement("span");
        main.className = "activity-main";
        const label = document.createElement("span");
        label.className = "activity-label";
        label.textContent = `شغّل ${group.length} من الأوامر`;
        main.appendChild(label);
        summary.append(iconCell, main);
        const total = group.reduce((sum, a) => sum + (a.duration_ms || 0), 0);
        if (total > 0) {
          const dur = document.createElement("span");
          dur.className = "activity-duration";
          dur.textContent = formatDuration(total);
          summary.appendChild(dur);
        }
        const body = document.createElement("div");
        body.className = "activity-details";
        for (const step of group) body.appendChild(activityRow(step));
        details.append(summary, body);
        timeline.appendChild(details);
      }
    } else {
      timeline.appendChild(activityRow(act));
      i += 1;
    }
  }
  host.appendChild(timeline);
}

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (chatRunning) return;
  const text = input.value.trim();
  if (!text) return;
  addUserBubble(text);
  input.value = "";

  // One assistant turn in place: live thinking row (real elapsed
  // time only, no invented thinking text) -> timeline + plain reply,
  // or an error block. Never duplicated.
  const turn = document.createElement("div");
  turn.className = "turn assistant-turn";
  const activityHost = document.createElement("div");
  activityHost.className = "activity-host";
  const runningLine = document.createElement("div");
  runningLine.className = "running-line";
  runningLine.innerHTML = `${ICONS.thinking}<span>التفكير — جارٍ انتظار رد OpenCode الحقيقي داخل بيئة لينكس...</span>`;
  const elapsed = document.createElement("span");
  elapsed.className = "elapsed";
  runningLine.appendChild(elapsed);
  const startedAt = Date.now();
  const ticker = window.setInterval(() => {
    elapsed.textContent = formatDuration(Date.now() - startedAt);
  }, 200);
  elapsed.textContent = formatDuration(0);
  const assistantText = document.createElement("div");
  assistantText.className = "assistant-text bubble assistant";
  assistantText.hidden = true;
  turn.append(activityHost, runningLine, assistantText);
  messagesEl.appendChild(turn);
  messagesEl.scrollTop = messagesEl.scrollHeight;

  chatRunning = true;
  input.disabled = true;
  refreshSendState();
  try {
    const reply = await invoke("chat_send", { text });
    window.clearInterval(ticker);
    runningLine.remove();
    renderActivities(activityHost, reply.activities);
    assistantText.textContent = reply.text;
    assistantText.hidden = false;
  } catch (error) {
    window.clearInterval(ticker);
    runningLine.remove();
    activityHost.remove();
    assistantText.remove();
    turn.className = "turn error-turn bubble error";
    turn.textContent = "خطأ: " + String(error);
  } finally {
    chatRunning = false;
    input.disabled = false;
    refreshSendState();
    input.focus();
    messagesEl.scrollTop = messagesEl.scrollHeight;
  }
});

// ---------- probe screen ----------
function appendSetupLine(line) {
  setupLog.hidden = false;
  const row = document.createElement("div");
  row.textContent = line;
  setupLog.appendChild(row);
  setupLog.scrollTop = setupLog.scrollHeight;
}

async function refreshStatus() {
  try {
    const status = await invoke("probe_status");
    probeStatus.textContent = status.detail;
    envPill.textContent = status.installed
      ? "البيئة جاهزة — Linux وOpenCode داخل التطبيق"
      : "البيئة غير مُعدّة — افتح الأدوات ← فحص البيئة للإعداد";
    probeBtn.textContent = status.installed
      ? "تشغيل فحص OpenCode"
      : "إعداد لينكس وتشغيل فحص OpenCode";
  } catch (error) {
    probeStatus.textContent = "تعذّر التحقق من حالة البيئة: " + error;
    envPill.textContent = "تعذّر التحقق من حالة البيئة";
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
    // The fixed probe result is shown in exactly ONE place.
    probeLog.textContent = output;
    probeLog.hidden = false;
    probeLog.scrollTop = probeLog.scrollHeight;
  } catch (error) {
    errorText = String(error);
  } finally {
    probeBtn.disabled = false;
    await refreshStatus();
    if (errorText !== null) {
      probeStatus.textContent = "خطأ: " + errorText;
    }
  }
});

// ---------- terminal screen (persistent guest shell) ----------
let terminalRunning = false;

function refreshTerminalState() {
  terminalRunBtn.disabled = terminalRunning || !terminalInput.value.trim();
  terminalInput.disabled = terminalRunning;
}
terminalInput.addEventListener("input", refreshTerminalState);

function appendTerminalEntry(text, note = false) {
  terminalHint.hidden = true;
  const entry = document.createElement("pre");
  entry.className = note ? "term-note" : "term-entry";
  if (note) entry.dir = "rtl";
  entry.textContent = text;
  terminalLog.appendChild(entry);
  terminalLog.scrollTop = terminalLog.scrollHeight;
}

terminalForm.addEventListener("submit", async (event) => {
  event.preventDefault();
  if (terminalRunning) return;
  const command = terminalInput.value.trim();
  if (!command) return;
  terminalInput.value = "";
  terminalRunning = true;
  terminalError.hidden = true;
  terminalError.textContent = "";
  terminalState.textContent = "جارٍ تنفيذ الأمر داخل جلسة Linux الدائمة...";
  refreshTerminalState();
  try {
    const output = await invoke("terminal_run", { command });
    appendTerminalEntry(output);
    terminalState.textContent = "الجلسة مستمرة — cd والمتغيرات محفوظة حتى إعادة التشغيل أو الخروج";
  } catch (error) {
    terminalError.hidden = false;
    terminalError.textContent = "خطأ: " + String(error);
    terminalState.textContent = "توقفت الطرفية — جرّب زر إعادة تشغيل الطرفية";
  } finally {
    terminalRunning = false;
    refreshTerminalState();
    terminalInput.focus();
    terminalLog.scrollTop = terminalLog.scrollHeight;
  }
});

terminalRestartBtn.addEventListener("click", async () => {
  terminalRestartBtn.disabled = true;
  try {
    const message = await invoke("terminal_restart");
    appendTerminalEntry(String(message), true);
    terminalError.hidden = true;
    terminalError.textContent = "";
    terminalState.textContent = "أُعيد تشغيل الجلسة من /root — cd والمتغيرات السابقة انتهت";
  } catch (error) {
    terminalError.hidden = false;
    terminalError.textContent = "خطأ: " + String(error);
  } finally {
    terminalRestartBtn.disabled = false;
  }
});

// ---------- settings ----------
function formatBytes(bytes) {
  const n = Number(bytes) || 0;
  const units = ["بايت", "كيلوبايت", "ميغابايت", "غيغابايت"];
  let v = n;
  let u = 0;
  while (v >= 1024 && u < units.length - 1) {
    v /= 1024;
    u += 1;
  }
  const shown = u === 0 ? `${Math.round(v)}` : `${Math.round(v * 10) / 10}`;
  return `${shown} ${units[u]}`;
}

let savedPolicy = "sensitive";
let savedTextSize = "normal";

function applyTextSize(size) {
  document.body.classList.toggle("text-large", size === "large");
}

async function refreshSettings() {
  const loadError = $("settings-load-error");
  try {
    const snap = await invoke("settings_snapshot");
    loadError.hidden = true;
    savedPolicy = snap.policy_mode;
    savedTextSize = snap.text_size;
    document.querySelectorAll('input[name="policy-mode"]').forEach((r) => {
      r.checked = r.value === snap.policy_mode;
    });
    document.querySelectorAll('input[name="text-size"]').forEach((r) => {
      r.checked = r.value === snap.text_size;
    });
    applyTextSize(snap.text_size);
    const ready = snap.installed ? "جاهز داخل التطبيق" : "غير مُعدّة بعد";
    $("set-agent-status").textContent = ready;
    $("set-oc-status").textContent = snap.installed
      ? `مثبّت — ${snap.detail}`
      : `غير مُعدّة بعد — ${snap.detail}`;
    $("set-oc-version").textContent = snap.opencode_version || "2.4.3";
    $("set-linux-version").textContent = `Ubuntu ${snap.ubuntu_version || "24.04.5"} · arm64`;
    $("set-package-count").textContent = snap.installed
      ? `${snap.package_count} حزمة مثبتة`
      : "غير مُعدّة بعد";
    $("set-rootfs-size").textContent = snap.installed ? formatBytes(snap.rootfs_bytes) : "غير مُعدّة بعد";
    $("set-opencode-size").textContent = snap.installed ? formatBytes(snap.opencode_bytes) : "غير مُعدّة بعد";
    $("set-cache-size").textContent = formatBytes(snap.cache_bytes);
    $("set-env-status").textContent = ready;
    $("set-app-version").textContent = snap.app_version || "0.6.1";
    $("set-last-error").textContent = snap.last_error || "لا أخطاء مسجّلة بعد.";
  } catch (error) {
    loadError.hidden = false;
    loadError.textContent = "تعذّر تحميل حالة الإعدادات: " + String(error);
  }
}

async function persistSettings(statusEl) {
  const policy = document.querySelector('input[name="policy-mode"]:checked')?.value || savedPolicy;
  const size = document.querySelector('input[name="text-size"]:checked')?.value || savedTextSize;
  try {
    await invoke("save_settings", { policyMode: policy, textSize: size });
    savedPolicy = policy;
    savedTextSize = size;
    applyTextSize(size);
    if (statusEl) statusEl.textContent = "حُفظت الإعدادات داخل التطبيق.";
  } catch (error) {
    // Revert the visual selection to the last saved values.
    document.querySelectorAll('input[name="policy-mode"]').forEach((r) => {
      r.checked = r.value === savedPolicy;
    });
    document.querySelectorAll('input[name="text-size"]').forEach((r) => {
      r.checked = r.value === savedTextSize;
    });
    applyTextSize(savedTextSize);
    if (statusEl) statusEl.textContent = "خطأ: تعذّر حفظ الإعدادات — " + String(error);
  }
}

document.querySelectorAll('input[name="policy-mode"]').forEach((radio) => {
  radio.addEventListener("change", () => persistSettings($("policy-status")));
});
document.querySelectorAll('input[name="text-size"]').forEach((radio) => {
  radio.addEventListener("change", () => persistSettings($("textsize-status")));
});

$("agent-opencode-open").addEventListener("click", () => {
  openSettingsSection("opencode");
});

$("connection-test-btn").addEventListener("click", async (event) => {
  const btn = event.currentTarget;
  const result = $("connection-result");
  btn.disabled = true;
  result.hidden = false;
  result.textContent = "جارٍ اختبار الاتصال من داخل Linux...";
  try {
    const output = await invoke("connection_test");
    result.textContent = String(output);
  } catch (error) {
    result.textContent = "خطأ: " + String(error);
  } finally {
    btn.disabled = false;
  }
});

$("reset-chat-btn").addEventListener("click", () => {
  $("reset-confirm").hidden = false;
});
$("reset-cancel-btn").addEventListener("click", () => {
  $("reset-confirm").hidden = true;
});
$("reset-confirm-btn").addEventListener("click", async () => {
  const status = $("reset-status");
  try {
    const message = await invoke("reset_chat_session");
    status.textContent = String(message);
  } catch (error) {
    status.textContent = "خطأ: " + String(error);
  } finally {
    $("reset-confirm").hidden = true;
  }
});

$("open-permissions-btn").addEventListener("click", async () => {
  const status = $("permissions-status");
  try {
    const message = await invoke("open_app_permissions");
    status.textContent = String(message);
  } catch (error) {
    status.textContent = String(error);
  }
});

// ---------- init ----------
showScreen("chat");
refreshSendState();
refreshTerminalState();
refreshStatus();
refreshSettings();
