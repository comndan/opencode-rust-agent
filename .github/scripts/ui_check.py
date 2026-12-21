#!/usr/bin/env python3
"""Mobile-viewport UI check for the built frontend (dist/).

Renders the real Vite-built frontend in headless Chromium at phone
viewports (390dp and 360dp), drives every screen through a mocked
Tauri IPC (window.__TAURI_INTERNALS__, mirroring @tauri-apps/api/mocks)
and asserts the phase-6 batch-1 contract:

  * forced dark theme (color-scheme: dark, dark layered surfaces,
    near-white readable text) + safe-area handling in CSS/markup
  * exactly ONE screen panel visible at a time in the 100dvh app
    column; the document never scrolls, no horizontal overflow
  * side drawer (المحادثة / الأدوات / الإعدادات pinned at bottom),
    tools screen with extensible tool cards (الطرفية، فحص البيئة)
  * chat screen: plain-text assistant reply, calm dark user bubble,
    live thinking row with elapsed time, activity timeline rows
    (thinking/tool/retry with durations, consecutive tools grouped
    under one collapsible "شغّل N من الأوامر" row), error bubble with
    exit code + first stderr line; probe/terminal UI absent from chat
  * terminal screen: persistent-session copy, run -> transcript entry
    exactly once with [exit=N] (including a shown nonzero 127), an
    infrastructure error shown in its RTL error line, empty input
    disabled, restart note appended
  * probe screen: Arabic progress in its RTL log, probe output in
    exactly ONE LTR bidi-isolated region ending [exit=0]
  * settings screen (phase 6b): a root page with the six sections as
    folder entries (الوكلاء، المزودون، OpenCode، بيئة Linux، المحادثة
    والبيانات، التطبيق); each folder opens ONLY its own page and its
    back control returns to the root, approval-mode
    and text-size selections persisted through the mock and applied
    (large text visibly grows), connection-test result shown,
    reset-chat two-step confirmation, permissions button status,
    last error/package count/storage values rendered
  * all controls >= 48dp where measured; screenshots of every screen
    and state are saved for human inspection as CI artifacts

Honest limits: this is a desktop-Chromium render of the frontend only.
It does NOT run the arm64 APK, an Android emulator, proot, or
OpenCode, and every backend reply is SAMPLE data from the mock IPC.
Terminal persistence was proven off-device separately (x64 rootfs +
host proot, same guest shell process); that proof is not exercised
here either.
"""

import json
import os
import re
import sys
import threading
from functools import partial
from http.server import SimpleHTTPRequestHandler, ThreadingHTTPServer
from pathlib import Path

ROOT = Path(__file__).resolve().parents[2]
DIST = ROOT / "dist"
SHOT_DIR = Path(os.environ.get("UI_SCREENSHOT_DIR", "ui-screenshots"))
if not SHOT_DIR.is_absolute():
    SHOT_DIR = ROOT / SHOT_DIR

SAMPLE_OUTPUT = """== uname ==
aarch64
uid=0(root) gid=0(root)
groups=0(root),3003,9997,21910,51910,99909997
== opencode --version ==
opencode v2.4.3
== opencode --help ==
DESCRIPTION
  OpenCode command line interface
USAGE
  opencode <subcommand> [flags] [<directory>]
[exit=0]"""

SAMPLE_REPLY = "هذا رد OpenCode التجريبي للتحقق من المحادثة."
SAMPLE_TERMINAL_OK = "$ echo $((2+3*4))\n14\n[exit=0]"
SAMPLE_TERMINAL_127 = "$ nosuchcmd-p6\n/bin/sh: 1: nosuchcmd-p6: not found\n[exit=127]"
SAMPLE_CONNECTION = "اتصال Linux بـ opencode.ai: ناجح\n93.184.215.14 opencode.ai\n[exit=0]"
SAMPLE_ACTIVITIES = [
    {"kind": "thinking", "label": "التفكير", "detail": "رموز التفكير: 42", "duration_ms": 1500},
    {"kind": "tool", "label": "تشغيل uname", "detail": "completed", "duration_ms": None},
    {"kind": "tool", "label": "تشغيل id", "detail": "completed", "duration_ms": None},
    {"kind": "thinking", "label": "التفكير", "detail": "", "duration_ms": 6500},
]

PROGRESS_LINES = [
    "بيئة لينكس وOpenCode جاهزان مسبقاً داخل التطبيق، لن يُعاد تنزيلهما.",
    "تشغيل الفحص داخل بيئة لينكس المعزولة (proot، بلا روت): uname و id و opencode --version",
]

INIT_SCRIPT = r"""
(() => {
  const callbacks = new Map();
  const listeners = new Map();
  let eventHandlerId = null;
  let saved = { policy_mode: "sensitive", text_size: "normal" };
  function registerCallback(callback, once = false) {
    const id = window.crypto.getRandomValues(new Uint32Array(1))[0];
    callbacks.set(id, (data) => {
      if (once) callbacks.delete(id);
      return callback && callback(data);
    });
    return id;
  }
  function runCallback(id, data) {
    const cb = callbacks.get(id);
    if (cb) cb(data);
  }
  const SAMPLE = __SAMPLE_JSON__;
  const PROGRESS = __PROGRESS_JSON__;
  const REPLY = __REPLY_JSON__;
  const TERMINAL_OK = __TERM_OK_JSON__;
  const TERMINAL_127 = __TERM_127_JSON__;
  const CONNECTION = __CONN_JSON__;
  const ACTIVITIES = __ACT_JSON__;
  window.__TAURI_EVENT_PLUGIN_INTERNALS__ = {
    unregisterListener: (_event, id) => callbacks.delete(id),
  };
  window.__TAURI_INTERNALS__ = {
    callbacks,
    transformCallback: registerCallback,
    unregisterCallback: (id) => callbacks.delete(id),
    runCallback,
    metadata: {
      currentWindow: { label: "main" },
      currentWebview: { windowLabel: "main", label: "main" },
    },
    convertFileSrc: (path) => path,
    invoke: async (cmd, args = {}) => {
      if (cmd === "plugin:event|listen") {
        eventHandlerId = args.handler;
        if (!listeners.has(args.event)) listeners.set(args.event, []);
        listeners.get(args.event).push(args.handler);
        return args.handler;
      }
      if (cmd.startsWith("plugin:event|")) return null;
      if (cmd === "probe_status") {
        return {
          installed: true,
          detail: "بيئة لينكس وOpenCode جاهزان داخل التطبيق — اضغط الزر لتشغيل الفحص.",
        };
      }
      if (cmd === "settings_snapshot") {
        return {
          installed: true,
          detail: "بيئة لينكس وOpenCode جاهزان داخل التطبيق.",
          ubuntu_version: "24.04.5",
          opencode_version: "2.4.3",
          app_version: "0.6.1",
          rootfs_bytes: 320 * 1024 * 1024,
          opencode_bytes: 123 * 1024 * 1024,
          cache_bytes: 0,
          package_count: 91,
          last_error: "لا أخطاء مسجّلة بعد.",
          policy_mode: saved.policy_mode,
          text_size: saved.text_size,
        };
      }
      if (cmd === "save_settings") {
        saved = { policy_mode: args.policyMode, text_size: args.textSize };
        return "حُفظت الإعدادات داخل التطبيق.";
      }
      if (cmd === "reset_chat_session") {
        return "تم مسح جلسة محادثة OpenCode. ستُنشأ جلسة جديدة عند الرسالة التالية.";
      }
      if (cmd === "open_app_permissions") {
        return "فُتحت صفحة أذونات التطبيق في إعدادات Android.";
      }
      if (cmd === "connection_test") {
        await new Promise((r) => setTimeout(r, 200));
        return CONNECTION;
      }
      if (cmd === "setup_and_probe") {
        for (const payload of PROGRESS) {
          if (eventHandlerId !== null) {
            runCallback(eventHandlerId, {
              event: "setup://progress",
              id: eventHandlerId,
              payload,
            });
          }
        }
        return SAMPLE;
      }
      if (cmd === "chat_send") {
        await new Promise((r) => setTimeout(r, 250));
        if (String(args.text || "").includes("__CHAT_ERROR__")) {
          throw new Error("تعذّر الحصول على رد من OpenCode (رمز الخروج 1).\nFIRST-STDERR-LINE panic sample");
        }
        return { text: REPLY, activities: ACTIVITIES };
      }
      if (cmd === "terminal_run") {
        await new Promise((r) => setTimeout(r, 200));
        const command = String(args.command || "");
        if (command.includes("__TERM_ERROR__")) {
          throw new Error("توقفت جلسة الطرفية قبل تنفيذ الأمر. FIRST-TERM-STDERR-LINE sample");
        }
        if (command.includes("nosuchcmd-p6")) return TERMINAL_127;
        return TERMINAL_OK;
      }
      if (cmd === "terminal_restart") {
        return "أُعيد تشغيل جلسة الطرفية من /root.";
      }
      return null;
    },
  };
})();
""".replace("__SAMPLE_JSON__", json.dumps(SAMPLE_OUTPUT, ensure_ascii=False)).replace("__PROGRESS_JSON__", json.dumps(PROGRESS_LINES, ensure_ascii=False)).replace("__REPLY_JSON__", json.dumps(SAMPLE_REPLY, ensure_ascii=False)).replace("__TERM_OK_JSON__", json.dumps(SAMPLE_TERMINAL_OK, ensure_ascii=False)).replace("__TERM_127_JSON__", json.dumps(SAMPLE_TERMINAL_127, ensure_ascii=False)).replace("__CONN_JSON__", json.dumps(SAMPLE_CONNECTION, ensure_ascii=False)).replace("__ACT_JSON__", json.dumps(SAMPLE_ACTIVITIES, ensure_ascii=False))

CHAT_CAPTURE_JS = r"""
() => {
  const cs = (sel) => { const el = document.querySelector(sel); return el ? getComputedStyle(el) : null; };
  const visible = (el) => !!el && !el.hidden && el.offsetParent !== null;
  const assistants = Array.from(document.querySelectorAll('#messages .assistant-text'));
  return {
    assistantText: (assistants.find(visible) || {}).textContent || "",
    assistantVisibleCount: assistants.filter(visible).length,
    errorText: (document.querySelector('#messages .bubble.error') || {}).textContent || "",
    errorCount: document.querySelectorAll('#messages .bubble.error').length,
    mineCount: document.querySelectorAll('#messages .bubble.mine').length,
    activityText: (document.querySelector('#messages .activity-timeline') || {}).textContent || "",
    activityRowCount: document.querySelectorAll('#messages .activity-row').length,
    hasToolGroup: Array.from(document.querySelectorAll('#messages summary')).some((s) => s.textContent.includes('شغّل 2 من الأوامر')),
    chatHasProbeOrTerminal: !!document.querySelector('#screen-chat #probe-log, #screen-chat #terminal-log, #screen-chat #command-log'),
    sendDisabled: document.getElementById('send').disabled,
    sendBtnHeight: document.getElementById('send').getBoundingClientRect().height,
    inputHeight: document.getElementById('message-input').getBoundingClientRect().height,
    inputBg: cs('#message-input') ? cs('#message-input').backgroundColor : null,
    assistantFontSize: parseFloat(cs('#messages .assistant-text').fontSize),
    envPillText: document.getElementById('env-pill').textContent,
  };
}
"""

TERMINAL_CAPTURE_JS = r"""
() => {
  const log = document.getElementById('terminal-log');
  const cs = getComputedStyle(log);
  return {
    entries: Array.from(document.querySelectorAll('.term-entry')).map((e) => e.textContent),
    noteText: (document.querySelector('.term-note') || {}).textContent || "",
    hintHidden: document.getElementById('terminal-hint').hidden,
    runDisabledWhenEmpty: document.getElementById('terminal-run').disabled,
    runBtnHeight: document.getElementById('terminal-run').getBoundingClientRect().height,
    inputHeight: document.getElementById('terminal-input').getBoundingClientRect().height,
    restartBtnHeight: document.getElementById('terminal-restart').getBoundingClientRect().height,
    logDirection: cs.direction,
    logUnicodeBidi: cs.unicodeBidi,
    logBg: cs.backgroundColor,
    logScrollWidth: log.scrollWidth,
    logClientWidth: log.clientWidth,
  };
}
"""

PROBE_CAPTURE_JS = r"""
() => {
  const probe = document.getElementById('probe-log');
  const cs = getComputedStyle(probe);
  return {
    probeText: probe.textContent,
    probeCount: document.querySelectorAll('#probe-log').length,
    setupChildCount: document.querySelectorAll('#setup-log div').length,
    direction: cs.direction,
    textAlign: cs.textAlign,
    unicodeBidi: cs.unicodeBidi,
    overflowWrap: cs.overflowWrap,
    whiteSpace: cs.whiteSpace,
    color: cs.color,
    backgroundColor: cs.backgroundColor,
    btnHeight: document.getElementById('probe-btn').getBoundingClientRect().height,
    scrollTop: probe.scrollTop,
    scrollHeight: probe.scrollHeight,
    clientHeight: probe.clientHeight,
    scrollWidth: probe.scrollWidth,
    clientWidth: probe.clientWidth,
  };
}
"""

SETTINGS_CAPTURE_JS = r"""
() => {
  const scroller = document.getElementById('settings-scroll');
  const heights = (sel) => Array.from(document.querySelectorAll(sel)).filter((el) => el.offsetParent !== null).map((el) => el.getBoundingClientRect().height);
  const assistant = document.querySelector('#messages .assistant-text');
  return {
    sectionIds: Array.from(document.querySelectorAll('.settings-section')).map((s) => s.id),
    rootVisible: (() => { const r = document.getElementById('settings-root'); return !!r && !r.hidden && r.offsetParent !== null; })(),
    visiblePageIds: Array.from(document.querySelectorAll('.settings-page')).filter((el) => !el.hidden && el.offsetParent !== null).map((el) => el.id),
    folderKeys: Array.from(document.querySelectorAll('[data-settings-open]')).map((el) => el.dataset.settingsOpen),
    folderCount: document.querySelectorAll('[data-settings-open]').length,
    folderHeights: heights('.settings-folder'),
    backCount: document.querySelectorAll('[data-settings-back]').length,
    policyChecked: (document.querySelector('input[name="policy-mode"]:checked') || {}).value || "",
    textSizeChecked: (document.querySelector('input[name="text-size"]:checked') || {}).value || "",
    bodyLarge: document.body.classList.contains('text-large'),
    policyStatus: document.getElementById('policy-status').textContent,
    textSizeStatus: document.getElementById('textsize-status').textContent,
    connectionResult: document.getElementById('connection-result').textContent,
    resetStatus: document.getElementById('reset-status').textContent,
    permissionsStatus: document.getElementById('permissions-status').textContent,
    lastError: document.getElementById('set-last-error').textContent,
    packageCount: document.getElementById('set-package-count').textContent,
    appVersion: document.getElementById('set-app-version').textContent,
    agentStatus: document.getElementById('set-agent-status').textContent,
    choiceHeights: heights('.choice'),
    smallBtnHeights: heights('#screen-settings .small-btn'),
    scrollerScrollWidth: scroller.scrollWidth,
    scrollerClientWidth: scroller.clientWidth,
    assistantFontSizeAfterLarge: assistant ? parseFloat(getComputedStyle(assistant).fontSize) : 0,
  };
}
"""

LAYOUT_CAPTURE_JS = r"""
() => {
  const cs = (sel) => { const el = document.querySelector(sel); return el ? getComputedStyle(el) : null; };
  const visiblePanels = Array.from(document.querySelectorAll('[data-panel]')).filter((p) => !p.hidden);
  return {
    visiblePanelCount: visiblePanels.length,
    visiblePanel: visiblePanels.length === 1 ? visiblePanels[0].dataset.panel : "",
    titleText: document.getElementById('screen-title').textContent,
    docScrollHeight: document.documentElement.scrollHeight,
    innerHeight: window.innerHeight,
    innerWidth: window.innerWidth,
    docScrollWidth: document.documentElement.scrollWidth,
    bodyScrollWidth: document.body.scrollWidth,
    htmlColorScheme: getComputedStyle(document.documentElement).colorScheme,
    bodyBg: cs('body') ? cs('body').backgroundColor : null,
    topbarBg: cs('.topbar') ? cs('.topbar').backgroundColor : null,
    bodyColor: cs('body') ? cs('body').color : null,
    topbarMarginTop: parseFloat(cs('.topbar').marginTop),
    drawerBtnHeight: document.getElementById('drawer-btn').getBoundingClientRect().height,
  };
}
"""


def luminance(rgb_text):
    """Relative luminance of an 'rgb(r, g, b)' computed color, or None."""
    if not rgb_text:
        return None
    m = re.match(r"rgba?\((\d+),\s*(\d+),\s*(\d+)", rgb_text)
    if not m:
        return None
    def lin(c):
        c = c / 255.0
        return c / 12.92 if c <= 0.03928 else ((c + 0.055) / 1.055) ** 2.4
    r, g, b = (lin(int(m.group(i))) for i in (1, 2, 3))
    return 0.2126 * r + 0.7152 * g + 0.0722 * b


def static_checks(failures):
    css = (ROOT / "src" / "styles.css").read_text(encoding="utf-8")
    html = (ROOT / "index.html").read_text(encoding="utf-8")
    js = (ROOT / "src" / "main.js").read_text(encoding="utf-8")
    order = ["settings-agents", "settings-providers", "settings-opencode", "settings-linux", "settings-chat", "settings-app"]
    positions = [html.find(f'id="{sid}"') for sid in order]
    checks = [
        ("color-scheme: dark" in css, "CSS forces color-scheme: dark"),
        ("env(safe-area-inset-top" in css, "CSS uses safe-area-inset-top"),
        ("env(safe-area-inset-bottom" in css, "CSS uses safe-area-inset-bottom"),
        ("unicode-bidi: isolate" in css, "outputs are bidi-isolated"),
        ("overflow-wrap: anywhere" in css, "long output wraps anywhere"),
        ('id="probe-log" class="command-output" dir="ltr"' in html, "single LTR probe-output region in HTML"),
        (html.count('id="probe-log"') == 1, "exactly one probe-output region"),
        ('id="setup-log" class="setup-log" dir="rtl"' in html, "RTL setup log in HTML"),
        ('name="theme-color" content="#0b0d10"' in html, "dark theme-color meta"),
        ("background:#0b0d10" in html.replace(" ", ""), "inline first-frame dark background"),
        ('id="drawer"' in html and 'data-nav="chat"' in html and 'data-nav="tools"' in html and 'data-nav="settings"' in html,
         "drawer with chat/tools/settings navigation in HTML"),
        ('id="tool-terminal"' in html and 'id="tool-probe"' in html, "extensible tool cards in HTML"),
        ('id="terminal-log"' in html and 'id="terminal-input"' in html and 'id="terminal-run"' in html and 'id="terminal-restart"' in html,
         "persistent terminal screen controls in HTML"),
        (all(p >= 0 for p in positions) and positions == sorted(positions), "six settings sections in approved order"),
        ("linux_command" not in js and "linux_command" not in html, "old one-shot linux_command path removed from UI and wiring"),
        ("id=\"command-input\"" not in html and "command-panel" not in html, "old one-shot command panel removed"),
        ("chat_send" in js, "composer is wired to the real chat command"),
        ("terminal_run" in js and "terminal_restart" in js, "terminal is wired to the persistent-session backend"),
        ("connection_test" in js and "settings_snapshot" in js and "save_settings" in js, "settings actions are wired to the backend"),
        ("جارٍ انتظار رد OpenCode" in js, "running/thinking state is shown while chat is in flight"),
        ("renderActivities" in js and "شغّل ${group.length} من الأوامر" in js, "activity timeline groups consecutive tool steps"),
        (".activity-timeline" in css and ".activity-row" in css, "activity timeline is styled"),
        (".bubble.error" in css or ".error-turn" in css, "chat error state is styled"),
        ("height: 100dvh" in css, "app column is exactly one viewport tall (phase 6)"),
        (".screen" in css and "flex: 1 1 auto" in css, "exactly one flexible screen region at a time"),
        ("مرحلة 6ب" in html, "phase-6b header copy present"),
        ('id="settings-root"' in html and html.count('data-settings-open=') == 6, "settings root shows six folder entries"),
        (all(f'id="settings-open-{k}"' in html for k in ("agents", "providers", "opencode", "linux", "chat", "app")), "one folder entry per settings section"),
        (html.count('class="settings-section settings-page"') == 6, "six settings pages, one per section"),
        (html.count('data-settings-back') == 6, "one back control per settings page"),
        (".settings-folder" in css and ".settings-back" in css, "settings folders and back controls are styled"),
        ("function openSettingsSection" in js and "function showSettingsRoot" in js, "settings folder navigation is wired"),
        ('openSettingsSection("opencode")' in js, "agent card opens the OpenCode settings page"),
        ("probeLog.scrollTop = probeLog.scrollHeight" in js, "filled probe output scrolls to its tail so [exit=N] is visible"),
        ("terminalLog.scrollTop = terminalLog.scrollHeight" in js, "terminal transcript stays pinned to its tail"),
    ]
    for ok, label in checks:
        print(("PASS " if ok else "FAIL ") + "static: " + label)
        if not ok:
            failures.append("static: " + label)


def dynamic_checks(cap, label, failures):
    def check(cond, what):
        print(("PASS " if cond else "FAIL ") + f"{label}: {what}")
        if not cond:
            failures.append(f"{label}: {what}")
    chat = cap.get("chat") or {}
    term = cap.get("terminal") or {}
    probe = cap.get("probe") or {}
    settings = cap.get("settings") or {}
    layout = cap.get("layout") or {}

    # Theme
    check(layout.get("htmlColorScheme") == "dark", "computed color-scheme is dark")
    for source, key, name in ((layout, "bodyBg", "body"), (layout, "topbarBg", "topbar"),
                              (chat, "inputBg", "composer input"), (probe, "backgroundColor", "probe output"),
                              (term, "logBg", "terminal log")):
        lum = luminance(source.get(key))
        check(lum is not None and lum < 0.08, f"{name} background is dark (lum={lum})")
    lum_text = luminance(layout.get("bodyColor"))
    check(lum_text is not None and lum_text > 0.6, "primary text is near-white")
    check((layout.get("topbarMarginTop") or 0) >= 10, f"top bar honours top safe area (marginTop={layout.get('topbarMarginTop')})")

    # Navigation / layout
    check(layout.get("visiblePanelCount") == 1, f"exactly one screen visible at the end (visible={layout.get('visiblePanel')!r})")
    check(layout.get("titleText") == "الإعدادات", "top bar title follows the visible screen")
    check((layout.get("docScrollHeight") or 999999) <= (layout.get("innerHeight") or 0) + 1,
          f"document does not scroll vertically (scrollHeight={layout.get('docScrollHeight')} <= vh {layout.get('innerHeight')})")
    check((layout.get("docScrollWidth") or 999999) <= (layout.get("innerWidth") or 0), "no horizontal overflow (document)")
    check((layout.get("bodyScrollWidth") or 999999) <= (layout.get("innerWidth") or 0), "no horizontal overflow (body)")
    check((layout.get("drawerBtnHeight") or 0) >= 48, "drawer button is at least 48dp tall")

    # Chat
    check(chat.get("assistantText") == SAMPLE_REPLY, "assistant plain-text reply shows the mocked reply exactly once")
    check(chat.get("assistantVisibleCount") == 1, "exactly one visible assistant reply")
    check(chat.get("mineCount") == 2, "both user messages rendered as user bubbles")
    check(chat.get("errorCount") == 1, "exactly one error bubble from the mocked chat failure")
    check("رمز الخروج 1" in (chat.get("errorText") or ""), "error bubble shows the exit code prominently")
    check("FIRST-STDERR-LINE" in (chat.get("errorText") or ""), "error bubble shows the first stderr line")
    check("التفكير" in (chat.get("activityText") or ""), "activity timeline shows thinking rows")
    check(chat.get("hasToolGroup") is True, "consecutive tool steps grouped under one collapsible row")
    check(chat.get("chatHasProbeOrTerminal") is False, "chat screen is free of probe/terminal panels")
    check(chat.get("sendDisabled") is True, "send stays disabled while the composer is empty")
    check((chat.get("sendBtnHeight") or 0) >= 48, "send button is at least 48dp tall")
    check((chat.get("inputHeight") or 0) >= 48, "composer input is at least 48dp tall")
    check("جاهزة" in (chat.get("envPillText") or ""), "composer env pill reflects the ready environment")

    # Terminal
    entries = term.get("entries") or []
    check(len(entries) == 2, f"terminal transcript has exactly the two successful entries (got {len(entries)})")
    check(bool(entries) and entries[0].startswith("$ echo") and "14" in entries[0] and entries[0].count("[exit=0]") == 1,
          "terminal success entry shows command once, result and exactly one [exit=0]")
    check(len(entries) > 1 and "[exit=127]" in entries[1], "terminal nonzero exit is shown as a normal transcript entry")
    check("FIRST-TERM-STDERR-LINE" in (cap.get("terminalErrorText") or ""), "terminal infrastructure error shows its first line in the RTL error line")
    check("أُعيد تشغيل جلسة الطرفية" in (term.get("noteText") or ""), "terminal restart note appended to transcript")
    check(term.get("hintHidden") is True, "terminal empty-hint hides after the first entry")
    check(term.get("runDisabledWhenEmpty") is True, "terminal run button disabled while the field is empty")
    check((term.get("runBtnHeight") or 0) >= 48, "terminal run button is at least 48dp tall")
    check((term.get("inputHeight") or 0) >= 48, "terminal input is at least 48dp tall")
    check((term.get("restartBtnHeight") or 0) >= 48, "terminal restart button is at least 48dp tall")
    check(term.get("logDirection") == "ltr" and term.get("logUnicodeBidi") == "isolate", "terminal transcript is LTR bidi-isolated")
    check((term.get("logScrollWidth") or 999999) <= (term.get("logClientWidth") or 0) + 1, "terminal transcript does not overflow sideways")

    # Probe
    check((probe.get("probeText") or "").startswith("== uname =="), "probe output starts with the fixed probe")
    check((probe.get("probeText") or "").count("[exit=0]") == 1, "probe output ends with exactly one [exit=0]")
    check(probe.get("probeCount") == 1, "exactly one probe output region")
    check((probe.get("setupChildCount") or 0) >= 2, "Arabic setup progress lines reached the RTL log")
    check(probe.get("direction") == "ltr" and probe.get("textAlign") == "left" and probe.get("unicodeBidi") == "isolate",
          "probe output is LTR, left-aligned, bidi-isolated")
    check(probe.get("overflowWrap") == "anywhere" and "pre-wrap" in (probe.get("whiteSpace") or ""),
          "probe output wraps anywhere preserving lines")
    lum_probe_text = luminance(probe.get("color"))
    check(lum_probe_text is not None and lum_probe_text > 0.5, "probe output text is light on dark")
    check((probe.get("btnHeight") or 0) >= 48, "probe button is at least 48dp tall")
    check((probe.get("scrollWidth") or 999999) <= (probe.get("clientWidth") or 0) + 1, "probe output does not overflow sideways")
    check(probe.get("scrollTop", 0) >= max(0, (probe.get("scrollHeight") or 0) - (probe.get("clientHeight") or 0)) - 2,
          "probe output scrolled to its tail ([exit=N] reachable)")

    # Settings
    check(settings.get("sectionIds") == ["settings-agents", "settings-providers", "settings-opencode", "settings-linux", "settings-chat", "settings-app"],
          f"settings renders the six sections in order (got {settings.get('sectionIds')})")
    check(settings.get("rootVisible") is True, "settings root (folder list) is visible instead of stacked section bodies")
    check(settings.get("visiblePageIds") == [], f"no section page is visible while the settings root is shown (got {settings.get('visiblePageIds')})")
    check(settings.get("folderKeys") == ["agents", "providers", "opencode", "linux", "chat", "app"],
          f"settings root folders are the six sections in order (got {settings.get('folderKeys')})")
    check(settings.get("folderCount") == 6, "settings root has exactly six folder entries")
    check(all(h >= 48 for h in (settings.get("folderHeights") or [0])), "settings folder rows are at least 48dp tall")
    check(settings.get("backCount") == 6, "each settings page has exactly one back control (six total)")
    nav = cap.get("settingsNav") or []
    expected_nav = {"agents": "settings-agents", "providers": "settings-providers", "opencode": "settings-opencode", "linux": "settings-linux", "chat": "settings-chat", "app": "settings-app"}
    check([n.get("opened") for n in nav] == list(expected_nav), f"every settings folder was opened (got {[n.get('opened') for n in nav]})")
    for entry in nav:
        key = entry.get("opened")
        check(entry.get("rootVisible") is False, f"settings root hides when {key} opens")
        check(entry.get("visiblePageIds") == [expected_nav.get(key)], f"{key} folder opens only its own settings page (got {entry.get('visiblePageIds')})")
        check((entry.get("backHeight") or 0) >= 48, f"{key} back control is at least 48dp tall")
        check(entry.get("titleText") == "الإعدادات", f"top bar title stays الإعدادات inside {key}")
        check((entry.get("scrollerScrollWidth") or 999999) <= (entry.get("scrollerClientWidth") or 0) + 1, f"{key} page has no horizontal overflow")
    check(settings.get("policyChecked") == "direct", "approval-mode selection applied and persisted")
    check("حُفظت الإعدادات" in (settings.get("policyStatus") or ""), "policy save confirmation shown")
    check(settings.get("textSizeChecked") == "large" and settings.get("bodyLarge") is True, "large text-size selection applied")
    check((settings.get("assistantFontSizeAfterLarge") or 0) > (chat.get("assistantFontSize") or 0),
          f"large text actually grows chat text ({chat.get('assistantFontSize')} -> {settings.get('assistantFontSizeAfterLarge')})")
    check("ناجح" in (settings.get("connectionResult") or "") and "[exit=0]" in (settings.get("connectionResult") or ""),
          "connection test shows the real-result format from inside Linux")
    check("تم مسح جلسة" in (settings.get("resetStatus") or ""), "reset chat session completed after confirmation")
    check("فُتحت صفحة أذونات" in (settings.get("permissionsStatus") or ""), "open-permissions button reports its result")
    check(settings.get("appVersion") == "0.6.1", "settings app version is 0.6.1")
    check("حزمة" in (settings.get("packageCount") or ""), "settings shows the installed-package count")
    check("جاهز" in (settings.get("agentStatus") or ""), "agents section shows the ready state")
    nav_choices = [h for entry in nav for h in (entry.get("choiceHeights") or [])]
    nav_small_btns = [h for entry in nav for h in (entry.get("smallBtnHeights") or [])]
    check(bool(nav_choices) and all(h >= 44 for h in nav_choices), "settings choice rows are at least 44dp tall inside their own pages")
    check(bool(nav_small_btns) and all(h >= 48 for h in nav_small_btns), "settings buttons are at least 48dp tall inside their own pages")
    check((settings.get("scrollerScrollWidth") or 999999) <= (settings.get("scrollerClientWidth") or 0) + 1,
          "settings scroller has no horizontal overflow")


class QuietHandler(SimpleHTTPRequestHandler):
    def log_message(self, fmt, *args):
        pass


def main():
    if not (DIST / "index.html").is_file():
        print(f"FAIL built frontend missing at {DIST} (run: bun run build)", file=sys.stderr)
        return 2
    failures = []
    static_checks(failures)

    try:
        from playwright.sync_api import sync_playwright
    except ImportError:
        print("FAIL playwright is not installed (CI installs it)", file=sys.stderr)
        return 2

    SHOT_DIR.mkdir(parents=True, exist_ok=True)
    server = ThreadingHTTPServer(("127.0.0.1", 0), partial(QuietHandler, directory=str(DIST)))
    port = server.server_address[1]
    thread = threading.Thread(target=server.serve_forever, daemon=True)
    thread.start()
    url = f"http://127.0.0.1:{port}/"
    print(f"serving {DIST} at {url}")

    try:
        with sync_playwright() as pw:
            browser = pw.chromium.launch(headless=True, args=["--no-sandbox"])
            for width, height in ((390, 844), (360, 800)):
                label = f"{width}x{height}"
                context = browser.new_context(
                    viewport={"width": width, "height": height},
                    device_scale_factor=2,
                    is_mobile=True,
                    has_touch=True,
                )
                page = context.new_page()
                page.add_init_script(script=INIT_SCRIPT)
                page.goto(url, wait_until="networkidle")
                page.wait_for_selector("#screen-chat", state="visible")
                page.wait_for_function(
                    "() => document.getElementById('env-pill').textContent.includes('البيئة جاهزة')"
                )
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-chat.png"))

                # Drawer -> tools -> terminal.
                page.click("#drawer-btn")
                page.wait_for_selector("#drawer", state="visible")
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-drawer.png"))
                page.click('#drawer .drawer-item[data-nav="tools"]')
                page.wait_for_selector("#tool-terminal", state="visible")
                page.click("#tool-terminal")
                page.wait_for_selector("#screen-terminal", state="visible")
                page.wait_for_function(
                    "() => document.getElementById('screen-title').textContent === 'الطرفية'"
                )

                # Terminal: infra error -> success -> nonzero -> restart.
                page.fill("#terminal-input", "__TERM_ERROR__ probe")
                page.click("#terminal-run")
                page.wait_for_function(
                    "() => document.getElementById('terminal-error').textContent.includes('FIRST-TERM-STDERR-LINE')"
                )
                terminal_error_text = page.evaluate(
                    "() => document.getElementById('terminal-error').textContent"
                )
                page.fill("#terminal-input", "echo $((2+3*4))")
                page.click("#terminal-run")
                page.wait_for_function(
                    "() => Array.from(document.querySelectorAll('.term-entry')).some((e) => e.textContent.includes('[exit=0]'))"
                )
                page.fill("#terminal-input", "nosuchcmd-p6")
                page.click("#terminal-run")
                page.wait_for_function(
                    "() => Array.from(document.querySelectorAll('.term-entry')).some((e) => e.textContent.includes('[exit=127]'))"
                )
                page.click("#terminal-restart")
                page.wait_for_function(
                    "() => { const n = document.querySelector('.term-note'); return n && n.textContent.includes('أُعيد تشغيل'); }"
                )
                terminal_cap = page.evaluate(TERMINAL_CAPTURE_JS)
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-terminal.png"))

                # Drawer -> tools -> probe screen.
                page.click("#drawer-btn")
                page.wait_for_selector("#drawer", state="visible")
                page.click('#drawer .drawer-item[data-nav="tools"]')
                page.click("#tool-probe")
                page.wait_for_selector("#screen-probe", state="visible")
                page.wait_for_function(
                    "() => document.getElementById('probe-btn').textContent.includes('فحص OpenCode')"
                )
                page.click("#probe-btn")
                page.wait_for_function(
                    "() => { const p = document.getElementById('probe-log');"
                    " return !p.hidden && p.textContent.includes('[exit=0]'); }"
                )
                page.wait_for_function(
                    "() => document.querySelectorAll('#setup-log div').length >= 2"
                )
                probe_cap = page.evaluate(PROBE_CAPTURE_JS)
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-probe.png"))

                # Drawer -> chat: success with timeline, then error.
                page.click("#drawer-btn")
                page.wait_for_selector("#drawer", state="visible")
                page.click('#drawer .drawer-item[data-nav="chat"]')
                page.wait_for_selector("#screen-chat", state="visible")
                page.fill("#message-input", "رسالة تجريبية للتحقق من شريط الأنشطة")
                page.click("#send")
                page.wait_for_function(
                    "() => { const b = document.querySelector('#messages .assistant-text');"
                    " return b && !b.hidden && b.textContent.length > 0"
                    " && document.querySelector('#messages .activity-timeline') !== null; }"
                )
                page.fill("#message-input", "__CHAT_ERROR__ probe")
                page.click("#send")
                page.wait_for_function(
                    "() => document.querySelector('#messages .bubble.error') !== null"
                )
                chat_cap = page.evaluate(CHAT_CAPTURE_JS)
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-chat-done.png"))

                # Drawer -> settings root: six folders, each opening only
                # its own page; back returns to the root. Interactions that
                # lived in the stacked page now run inside their section.
                page.click("#drawer-btn")
                page.wait_for_selector("#drawer", state="visible")
                page.click("#drawer-settings")
                page.wait_for_selector("#screen-settings", state="visible")
                page.wait_for_selector("#settings-root", state="visible")
                page.wait_for_selector('[data-settings-open="agents"]', state="visible")
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-settings-root.png"))
                settings_nav = []
                section_order = [("agents", "settings-agents"), ("providers", "settings-providers"), ("opencode", "settings-opencode"), ("linux", "settings-linux"), ("chat", "settings-chat"), ("app", "settings-app")]
                for key, sid in section_order:
                    page.click('[data-settings-open="' + key + '"]')
                    page.wait_for_selector("#" + sid, state="visible")
                    page.wait_for_function("() => { const r = document.getElementById('settings-root'); const vis = Array.from(document.querySelectorAll('.settings-page')).filter((el) => !el.hidden && el.offsetParent !== null).map((el) => el.id); return r.hidden && vis.length === 1 && vis[0] === '" + sid + "'; }")
                    nav_cap = page.evaluate("""(key) => { const scroller = document.getElementById('settings-scroll'); const root = document.getElementById('settings-root'); const page = document.querySelector('.settings-page:not([hidden])'); const back = page ? page.querySelector('[data-settings-back]') : null; return { opened: key, rootVisible: !!root && !root.hidden && root.offsetParent !== null, visiblePageIds: Array.from(document.querySelectorAll('.settings-page')).filter((el) => !el.hidden && el.offsetParent !== null).map((el) => el.id), backHeight: back ? back.getBoundingClientRect().height : 0, choiceHeights: page ? Array.from(page.querySelectorAll('.choice')).filter((el) => el.offsetParent !== null).map((el) => el.getBoundingClientRect().height) : [], smallBtnHeights: page ? Array.from(page.querySelectorAll('.small-btn')).filter((el) => el.offsetParent !== null).map((el) => el.getBoundingClientRect().height) : [], titleText: document.getElementById('screen-title').textContent, scrollerScrollWidth: scroller.scrollWidth, scrollerClientWidth: scroller.clientWidth }; }""", key)
                    settings_nav.append(nav_cap)
                    page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-settings-{key}.png"))
                    if key == "agents":
                        page.check('input[name="policy-mode"][value="direct"]')
                        page.wait_for_function("() => document.getElementById('policy-status').textContent.includes('حُفظت')")
                    elif key == "providers":
                        page.click("#connection-test-btn")
                        page.wait_for_function("() => document.getElementById('connection-result').textContent.includes('ناجح')")
                    elif key == "linux":
                        page.wait_for_function("() => document.getElementById('set-package-count').textContent.includes('حزمة')")
                    elif key == "chat":
                        page.click("#reset-chat-btn")
                        page.wait_for_selector("#reset-confirm", state="visible")
                        page.click("#reset-cancel-btn")
                        page.wait_for_selector("#reset-confirm", state="hidden")
                        page.click("#reset-chat-btn")
                        page.click("#reset-confirm-btn")
                        page.wait_for_function("() => document.getElementById('reset-status').textContent.includes('تم مسح جلسة')")
                    elif key == "app":
                        page.check('input[name="text-size"][value="large"]')
                        page.wait_for_function("() => document.body.classList.contains('text-large') && document.getElementById('textsize-status').textContent.includes('حُفظت')")
                        page.click("#open-permissions-btn")
                        page.wait_for_function("() => document.getElementById('permissions-status').textContent.includes('فُتحت صفحة أذونات')")
                    page.click("#" + sid + " [data-settings-back]")
                    page.wait_for_selector("#settings-root", state="visible")
                    page.wait_for_selector("#" + sid, state="hidden")
                # Agents card shortcut lands on the OpenCode page, back to root.
                page.click('[data-settings-open="agents"]')
                page.wait_for_selector("#settings-agents", state="visible")
                page.click("#agent-opencode-open")
                page.wait_for_selector("#settings-opencode", state="visible")
                page.click("#settings-opencode [data-settings-back]")
                page.wait_for_selector("#settings-root", state="visible")
                settings_cap = page.evaluate(SETTINGS_CAPTURE_JS)
                layout_cap = page.evaluate(LAYOUT_CAPTURE_JS)
                page.screenshot(path=str(SHOT_DIR / f"ui-{width}x{height}-settings.png"))

                cap = {
                    "chat": chat_cap,
                    "terminal": terminal_cap,
                    "terminalErrorText": terminal_error_text,
                    "probe": probe_cap,
                    "settings": settings_cap,
                    "settingsNav": settings_nav,
                    "layout": layout_cap,
                }
                print(f"[{label}] captures: " + json.dumps(cap, ensure_ascii=False, sort_keys=True)[:3000])
                print(f"[{label}] screenshots: {SHOT_DIR} (ui-{width}x{height}-*.png)")
                dynamic_checks(cap, label, failures)
                context.close()
            browser.close()
    finally:
        server.shutdown()

    if failures:
        print("\nUI CHECK FAILURES:")
        for f in failures:
            print(" - " + f)
        return 1
    print("\nALL UI CHECKS PASSED")
    return 0


if __name__ == "__main__":
    sys.exit(main())
