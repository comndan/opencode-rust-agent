#!/usr/bin/env python3
"""Mobile-viewport UI check for the built frontend (dist/).

Renders the real Vite-built frontend in headless Chromium at phone
viewports (390dp and 360dp), drives the probe button through a mocked
Tauri IPC (window.__TAURI_INTERNALS__, mirroring @tauri-apps/api/mocks)
that emits Arabic setup-progress lines and returns SAMPLE probe output,
then asserts the phase-3b layout contract:

  * forced dark theme (color-scheme: dark, dark layered surfaces,
    near-white readable text)
  * top/bottom safe-area handling present in CSS, header/composer
    padding honoured in the layout
  * probe output in exactly ONE LTR, bidi-isolated region (no duplicate
    chat bubble), Arabic progress in its RTL container
  * no horizontal overflow at either viewport; controls >= 44dp tall
  * phase-5 free-command panel: run -> output exactly once in its own
    LTR region with [exit=N], error case shows exit code + first stderr
    line in its RTL status line, empty command disabled, and commands
    never create chat bubbles
  * phase-5b layout contract: the app column is one viewport tall and
    never document-scrolls; header/probe/command/composer stack in flow
    with no overlap, the probe button is fully visible below the header,
    and only output regions shrink/scroll internally

Honest limits: this is a desktop-Chromium render of the frontend only.
It does NOT run the arm64 APK, an Android emulator, proot, or OpenCode,
and the probe output is sample data injected by the mock. Chat replies are
likewise sample data from a mocked chat_send; the real OpenCode CLI,
proot and network are not exercised here. Screenshots are
saved for human inspection as CI artifacts. Free-command outputs are
likewise sample data from a mocked linux_command; real proot shell
execution is not exercised here.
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

SAMPLE_COMMAND_OUTPUT = "$ echo $((2+3*4))\n14\n[exit=0]"

PROGRESS_LINES = [
    "بيئة لينكس وOpenCode جاهزان مسبقاً داخل التطبيق، لن يُعاد تنزيلهما.",
    "تشغيل الفحص داخل بيئة لينكس المعزولة (proot، بلا روت): uname و id و opencode --version",
]

INIT_SCRIPT = r"""
(() => {
  const callbacks = new Map();
  const listeners = new Map();
  let eventHandlerId = null;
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
  const COMMAND_OUTPUT = __COMMAND_JSON__;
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
        return { text: REPLY };
      }
      if (cmd === "linux_command") {
        await new Promise((r) => setTimeout(r, 250));
        if (String(args.command || "").includes("__CMD_ERROR__")) {
          throw new Error("تعذّر تنفيذ الأمر (رمز الخروج 127): FIRST-CMD-STDERR-LINE command not found sample");
        }
        return COMMAND_OUTPUT;
      }
      return null;
    },
  };
})();
""".replace("__SAMPLE_JSON__", json.dumps(SAMPLE_OUTPUT, ensure_ascii=False)).replace(
    "__PROGRESS_JSON__", json.dumps(PROGRESS_LINES, ensure_ascii=False)
).replace("__REPLY_JSON__", json.dumps(SAMPLE_REPLY, ensure_ascii=False)).replace("__COMMAND_JSON__", json.dumps(SAMPLE_COMMAND_OUTPUT, ensure_ascii=False))

METRICS_JS = r"""
() => {
  const cs = (sel) => {
    const el = document.querySelector(sel);
    return el ? getComputedStyle(el) : null;
  };
  const bg = (sel) => { const c = cs(sel); return c ? c.backgroundColor : null; };
  const fg = (sel) => { const c = cs(sel); return c ? c.color : null; };
  const probe = document.getElementById('probe-log');
  const commandLog = document.getElementById('command-log');
  const commandStatus = document.getElementById('command-status');
  const setup = document.getElementById('setup-log');
  const bodyText = document.body.innerText;
  const h1 = document.querySelector('.header h1').getBoundingClientRect();
  const rect = (sel) => {
    const r = document.querySelector(sel).getBoundingClientRect();
    return { top: r.top, bottom: r.bottom, left: r.left, right: r.right, width: r.width, height: r.height };
  };
  return {
    innerWidth: window.innerWidth,
    innerHeight: window.innerHeight,
    docScrollHeight: document.documentElement.scrollHeight,
    appRect: rect('.app'),
    headerRect: rect('.header'),
    probeBtnRect: rect('#probe-btn'),
    probePanelRect: rect('.probe-panel'),
    messagesRect: rect('#messages'),
    commandPanelRect: rect('.command-panel'),
    composerRect: rect('#composer'),
    probeLogRect: rect('#probe-log'),
    commandLogRect: rect('#command-log'),
    probeScrollTop: probe.scrollTop,
    probeScrollHeight: probe.scrollHeight,
    probeClientHeight: probe.clientHeight,
    commandScrollTop: commandLog.scrollTop,
    commandScrollHeight: commandLog.scrollHeight,
    commandClientHeight: commandLog.clientHeight,
    docScrollWidth: document.documentElement.scrollWidth,
    bodyScrollWidth: document.body.scrollWidth,
    htmlColorScheme: getComputedStyle(document.documentElement).colorScheme,
    bodyBg: bg('body'),
    headerBg: bg('.header'),
    panelBg: bg('.probe-panel'),
    composerBg: bg('.composer'),
    inputBg: bg('#message-input'),
    probeBg: bg('#probe-log'),
    setupBg: bg('#setup-log'),
    bodyColor: fg('body'),
    headerPColor: fg('.header p'),
    probeColor: fg('#probe-log'),
    setupColor: fg('#setup-log'),
    headerPaddingTop: parseFloat(cs('.header').paddingTop),
    composerPaddingBottom: parseFloat(cs('.composer').paddingBottom),
    probeDirection: getComputedStyle(probe).direction,
    probeTextAlign: getComputedStyle(probe).textAlign,
    probeUnicodeBidi: getComputedStyle(probe).unicodeBidi,
    probeOverflowWrap: getComputedStyle(probe).overflowWrap,
    probeWhiteSpace: getComputedStyle(probe).whiteSpace,
    probeScrollWidth: probe.scrollWidth,
    probeClientWidth: probe.clientWidth,
    setupDirection: getComputedStyle(setup).direction,
    setupChildCount: setup.children.length,
    commandLogCount: document.querySelectorAll('#command-log').length,
    commandText: commandLog.textContent,
    commandLogHidden: commandLog.hidden,
    commandStatusText: commandStatus.textContent,
    commandStatusHidden: commandStatus.hidden,
    commandRunDisabled: document.getElementById('command-run').disabled,
    commandDirection: getComputedStyle(commandLog).direction,
    commandUnicodeBidi: getComputedStyle(commandLog).unicodeBidi,
    commandScrollWidth: commandLog.scrollWidth,
    commandClientWidth: commandLog.clientWidth,
    commandBtnHeight: document.getElementById('command-run').getBoundingClientRect().height,
    commandInputHeight: document.getElementById('command-input').getBoundingClientRect().height,
    outputRegionCount: document.querySelectorAll('.command-output').length,
    probeLogCount: document.querySelectorAll('#probe-log').length,
    bubbleCount: document.querySelectorAll('#messages .bubble').length,
    outputBubbleCount: document.querySelectorAll('#messages .bubble.output, #messages .command-output').length,
    assistantCount: document.querySelectorAll('#messages .bubble.assistant').length,
    errorCount: document.querySelectorAll('#messages .bubble.error').length,
    errorText: (document.querySelector('#messages .bubble.error') || {}).textContent || "",
    assistantText: (document.querySelector('#messages .bubble.assistant') || {}).textContent || "",
    sendDisabled: document.getElementById('send').disabled,
    versionOccurrences: bodyText.split('opencode v2.4.3').length - 1,
    exitOccurrences: bodyText.split('[exit=0]').length - 1,
    probeText: probe.textContent,
    probeBtnHeight: document.getElementById('probe-btn').getBoundingClientRect().height,
    sendBtnHeight: document.getElementById('send').getBoundingClientRect().height,
    inputHeight: document.getElementById('message-input').getBoundingClientRect().height,
    headerRectTop: document.querySelector('.header').getBoundingClientRect().top,
    h1Width: h1.width,
    h1ScrollWidth: document.querySelector('.header h1').scrollWidth,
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
    checks = [
        ("color-scheme: dark" in css, "CSS forces color-scheme: dark"),
        ("env(safe-area-inset-top" in css, "CSS uses safe-area-inset-top"),
        ("env(safe-area-inset-bottom" in css, "CSS uses safe-area-inset-bottom"),
        ("unicode-bidi: isolate" in css, "command output is bidi-isolated"),
        ("overflow-wrap: anywhere" in css, "long output wraps anywhere"),
        ('id="probe-log" class="command-output" dir="ltr"' in html, "single LTR probe-output region in HTML"),
        ('id="setup-log" class="setup-log" dir="rtl"' in html, "RTL setup log in HTML"),
        ('name="theme-color" content="#0c1118"' in html, "dark theme-color meta"),
        ("background:#0c1118" in html.replace(" ", ""), "inline first-frame dark background"),
        ("addBubble(output" not in js, "probe output is not duplicated into a chat bubble"),
        ("chat_send" in js, "composer is wired to the real chat command"),
        ("جارٍ انتظار رد OpenCode" in js, "running state is shown while chat is in flight"),
        (".bubble.error" in css, "chat error bubble is styled"),
        ("linux_command" in js, "free-command panel is wired to the linux_command backend"),
        ("جارٍ تنفيذ الأمر داخل بيئة Linux" in js, "command running state is shown in Arabic"),
        ('id="command-log" class="command-output" dir="ltr"' in html, "single LTR command-output region in HTML"),
        ('id="command-input"' in html and 'id="command-run"' in html, "command field and run button in HTML"),
        (".command-panel" in css and ".command-status" in css, "command panel and status line are styled"),
        ("height: 100dvh" in css, "app column is exactly one viewport tall (phase 5b)"),
        ("flex: 0 0 auto" in css and "flex: 1 0 120px" in css, "header/composer never shrink; messages is the only elastic region"),
        ("min-height: 0" in css, "output regions may shrink internally instead of clipping controls"),
        ("max-height: min(168px, 22dvh)" in css, "probe output cap scales with viewport height"),
        ("max-height: min(112px, 15dvh)" in css, "command output cap scales with viewport height"),
        ("مرحلة 5ب" in html, "header copy is the shortened phase-5b text"),
        ("probeLog.scrollTop = probeLog.scrollHeight" in js and "commandLog.scrollTop = commandLog.scrollHeight" in js,
         "filled output blocks scroll to their tail so [exit=N] is visible"),
        ("ResizeObserver" in js, "output tails stay pinned when panels resize (phase 5b)"),
    ]
    for ok, label in checks:
        print(("PASS " if ok else "FAIL ") + "static: " + label)
        if not ok:
            failures.append("static: " + label)


def dynamic_checks(metrics, label, failures):
    def check(cond, what):
        print(("PASS " if cond else "FAIL ") + f"{label}: {what}")
        if not cond:
            failures.append(f"{label}: {what}")
    lum = {k: luminance(metrics.get(k)) for k in
           ("bodyBg", "headerBg", "panelBg", "composerBg", "inputBg", "probeBg", "setupBg",
            "bodyColor", "headerPColor", "probeColor", "setupColor")}
    check(metrics["htmlColorScheme"] == "dark", "computed color-scheme is dark")
    for key in ("bodyBg", "headerBg", "panelBg", "composerBg", "probeBg"):
        check(lum[key] is not None and lum[key] < 0.08, f"{key} is dark (lum={lum[key]})")
    check(lum["inputBg"] is not None and lum["inputBg"] < 0.10, f"inputBg is dark (lum={lum['inputBg']})")
    check(lum["setupBg"] is not None and lum["setupBg"] < 0.10, f"setupBg is dark (lum={lum['setupBg']})")
    check(lum["bodyColor"] is not None and lum["bodyColor"] > 0.6, "primary text is near-white")
    check(lum["headerPColor"] is not None and lum["headerPColor"] > 0.25, "header secondary text stays readable")
    check(lum["probeColor"] is not None and lum["probeColor"] > 0.5, "output text is light on dark")
    check(metrics["headerPaddingTop"] >= 14, f"header top padding honours safe area (paddingTop={metrics['headerPaddingTop']})")
    check(metrics["composerPaddingBottom"] >= 12, f"composer bottom padding honours safe area (paddingBottom={metrics['composerPaddingBottom']})")
    check(metrics["probeDirection"] == "ltr", "probe output direction is ltr")
    check(metrics["probeTextAlign"] == "left", "probe output is left-aligned")
    check(metrics["probeUnicodeBidi"] == "isolate", "probe output is bidi-isolated")
    check(metrics["probeOverflowWrap"] == "anywhere", "probe output wraps anywhere")
    check("pre-wrap" in (metrics["probeWhiteSpace"] or ""), "probe output preserves wrapped lines")
    check(metrics["setupDirection"] == "rtl", "Arabic setup log direction is rtl")
    check(metrics["setupChildCount"] >= 2, "Arabic setup progress lines reached the RTL log")
    check(metrics["outputRegionCount"] == 2 and metrics["probeLogCount"] == 1 and metrics["commandLogCount"] == 1,
          "exactly two output regions: one probe + one command")
    check(metrics["bubbleCount"] == 4 and metrics["outputBubbleCount"] == 0,
          "user+assistant+error bubbles only; probe output not duplicated into chat")
    check(metrics["assistantCount"] == 1, "exactly one assistant reply bubble")
    check(metrics["errorCount"] == 1, "exactly one error bubble from the mocked chat failure")
    check(metrics["assistantText"] == SAMPLE_REPLY, "assistant bubble shows the mocked reply exactly once")
    check("رمز الخروج 1" in metrics.get("errorText", ""), "error bubble shows the exit code prominently")
    check("FIRST-STDERR-LINE" in metrics.get("errorText", ""), "error bubble shows the first stderr line")
    check(metrics["sendDisabled"] is True, "send stays disabled while the composer is empty")
    check(metrics["versionOccurrences"] == 1, "sample version string appears exactly once")
    check(metrics["exitOccurrences"] == 2, "[exit=0] appears exactly twice (probe + command)")
    check((metrics.get("commandText") or "").startswith("$ echo"), "command output shows the command once")
    check("14" in (metrics.get("commandText") or "") and (metrics.get("commandText") or "").count("[exit=0]") == 1,
          "command output shows its result and exactly one [exit=0]")
    check(metrics.get("commandLogHidden") is False, "command output is visible after a successful run")
    check("FIRST-CMD-STDERR-LINE" in (metrics.get("commandErrorText") or ""),
          "command error case shows the first stderr line (captured before the success run)")
    check("127" in (metrics.get("commandErrorText") or ""), "command error case shows the exit code")
    check(metrics.get("commandRunDisabled") is True, "run button is disabled while the command field is empty")
    check(metrics.get("commandDirection") == "ltr", "command output direction is ltr")
    check(metrics.get("commandUnicodeBidi") == "isolate", "command output is bidi-isolated")
    check((metrics["probeText"] or "").startswith("== uname =="), "probe output starts with the fixed probe")
    check(metrics["docScrollWidth"] <= metrics["innerWidth"], f"no horizontal overflow (doc {metrics['docScrollWidth']} <= vw {metrics['innerWidth']})")
    check(metrics["bodyScrollWidth"] <= metrics["innerWidth"], "body has no horizontal overflow")
    check(metrics["probeScrollWidth"] <= metrics["probeClientWidth"] + 1, "output block itself does not overflow sideways")
    check(metrics["probeBtnHeight"] >= 44, "probe button is at least 44dp tall")
    check(metrics.get("commandBtnHeight", 0) >= 44, "command run button is at least 44dp tall")
    check(metrics.get("commandInputHeight", 0) >= 44, "command input is at least 44dp tall")
    check(metrics.get("commandScrollWidth", 0) <= metrics.get("commandClientWidth", 0) + 1,
          "command output block does not overflow sideways")
    check(metrics["sendBtnHeight"] >= 44, "send button is at least 44dp tall")
    check(metrics["inputHeight"] >= 44, "composer input is at least 44dp tall")
    check(0 <= metrics["headerRectTop"] < 1, "header starts at the very top (safe-area paint area)")
    check(metrics["h1ScrollWidth"] <= max(metrics["innerWidth"], metrics["h1Width"] + 32), "title does not overflow horizontally")
    # Phase 5b structural layout: fully-expanded mock state (probe output +
    # 4 chat bubbles + command output all visible) must still stack every
    # section inside the viewport with no overlap and no clipping.
    vh = metrics.get("innerHeight") or 0
    check(metrics.get("docScrollHeight", 999999) <= vh + 1,
          f"document does not scroll vertically (scrollHeight={metrics.get('docScrollHeight')} <= vh {vh})")
    def _rect(key):
        return metrics.get(key) or {}
    def _inside_viewport(key, label):
        r = _rect(key)
        ok = (bool(r) and r.get("left", -999) >= -1 and r.get("top", -999) >= -1
              and r.get("right", 999999) <= metrics["innerWidth"] + 1
              and r.get("bottom", 999999) <= vh + 1)
        check(ok, f"{label} fully inside viewport (top={r.get('top')}, bottom={r.get('bottom')}, vh={vh})")
    def _stacked(upper_key, lower_key, label):
        u, l = _rect(upper_key), _rect(lower_key)
        check(bool(u) and bool(l) and u.get("bottom", 999999) <= l.get("top", -999) + 1,
              f"{label} stacked without overlap (bottom={u.get('bottom')} <= top={l.get('top')})")
    _stacked("headerRect", "probePanelRect", "header -> probe panel")
    _stacked("headerRect", "probeBtnRect", "header -> probe button (not clipped under header)")
    _stacked("probePanelRect", "messagesRect", "probe panel -> messages")
    _stacked("messagesRect", "commandPanelRect", "messages -> command panel")
    _stacked("commandPanelRect", "composerRect", "command panel -> composer")
    for _key, _label in (("headerRect", "header"), ("probeBtnRect", "probe button"),
                         ("probePanelRect", "probe panel"), ("messagesRect", "messages"),
                         ("commandPanelRect", "command panel"), ("composerRect", "composer"),
                         ("probeLogRect", "probe output"), ("commandLogRect", "command output")):
        _inside_viewport(_key, _label)
    check((_rect("messagesRect").get("height") or 0) >= 100,
          f"messages keeps a usable height in expanded state (height={_rect('messagesRect').get('height')})")
    _pp, _pr = _rect("probePanelRect"), _rect("probeLogRect")
    check(bool(_pp) and bool(_pr) and _pr.get("top", -999) >= _pp.get("top", 999999) - 1
          and _pr.get("bottom", 999999) <= _pp.get("bottom", -999) + 1,
          "probe output stays inside its panel")
    _cp, _cr = _rect("commandPanelRect"), _rect("commandLogRect")
    check(bool(_cp) and bool(_cr) and _cr.get("top", -999) >= _cp.get("top", 999999) - 1
          and _cr.get("bottom", 999999) <= _cp.get("bottom", -999) + 1,
          "command output stays inside its panel")
    check(metrics.get("probeScrollTop", 0) >= max(0, (metrics.get("probeScrollHeight") or 0) - (metrics.get("probeClientHeight") or 0)) - 2,
          "probe output scrolled to its tail ([exit=N] reachable)")
    check(metrics.get("commandScrollTop", 0) >= max(0, (metrics.get("commandScrollHeight") or 0) - (metrics.get("commandClientHeight") or 0)) - 2,
          "command output scrolled to its tail ([exit=N] reachable)")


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
                page.wait_for_selector("#probe-btn", state="visible")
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
                page.fill("#message-input", "رسالة تجريبية للتحقق من المقاسات")
                page.click("#send")
                page.wait_for_function(
                    "() => Array.from(document.querySelectorAll('#messages .bubble.mine'))"
                    ".some((b) => b.textContent.includes('رسالة تجريبية'))"
                )
                page.wait_for_function(
                    "() => { const b = document.querySelector('#messages .bubble.assistant');"
                    " return b && !b.classList.contains('running') && b.textContent.length > 0; }"
                )
                page.fill("#message-input", "__CHAT_ERROR__ probe")
                page.click("#send")
                page.wait_for_function(
                    "() => document.querySelector('#messages .bubble.error') !== null"
                )
                page.fill("#command-input", "__CMD_ERROR__ probe")
                page.click("#command-run")
                page.wait_for_function(
                    "() => document.getElementById('command-status').textContent.includes('FIRST-CMD-STDERR-LINE')"
                )
                command_error_text = page.evaluate(
                    "() => document.getElementById('command-status').textContent"
                )
                page.fill("#command-input", "echo $((2+3*4))")
                page.click("#command-run")
                page.wait_for_function(
                    "() => { const p = document.getElementById('command-log');"
                    " return !p.hidden && p.textContent.includes('[exit=0]'); }"
                )
                metrics = page.evaluate(METRICS_JS)
                metrics["commandErrorText"] = command_error_text
                shot = SHOT_DIR / f"ui-{width}x{height}.png"
                page.screenshot(path=str(shot))
                print(f"[{label}] metrics: " + json.dumps(
                    {k: v for k, v in metrics.items() if k not in ("probeText", "commandText")},
                    ensure_ascii=False, sort_keys=True))
                print(f"[{label}] screenshot: {shot}")
                dynamic_checks(metrics, label, failures)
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
