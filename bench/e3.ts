// Agent-loop measurements for roadmap v2 (stage E3).
//
// Runs the same tasks twice through `vink mcp`, the way an agent does:
//   - "before": the E0 tools, one action per call and a screenshot to check
//     each step;
//   - "after": the E3 tools (vink_act, vink_wait_visual, vink_observe,
//     vink_clipboard, vink_verify_change).
// For each task it counts MCP tool calls, image tokens (width * height / 750),
// text returned (chars) and wall time, and prints a JSON report.
//
// The "before" flows are optimistic: they take one screenshot per check and
// never poll, although an agent cannot know when a frame is ready and often
// has to look again. The reduction measured here is therefore a lower bound.
//
//   node bench/e3.ts [--exe <vink.exe>] [--runs 3] [--scenarios notepad,dx11,verify,fl27]
//                    [--dx11-exe <dx11-spin.exe>] [--fl27-exe <FL 2027 start.exe>]
//
// fl27 needs the game installed (and allowed, with an elevated agent).
//
// Requires Node 22.6+ (runs TypeScript directly) and a running session (`vink up`).

import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { Vink, type ToolResult } from "../sdk/typescript/src/index.ts";

function arg(name: string, fallback: string): string {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

const exe = arg("exe", "vink");
const runs = Number(arg("runs", "3"));
const scenarios = arg("scenarios", "notepad,dx11,verify,fl27").split(",");
const fl27Exe = arg("fl27-exe", "C:\\Games\\SP Football Life 2027\\FL 2027 start.exe");
const dx11Exe = arg(
  "dx11-exe",
  new URL("../target/release/dx11-spin.exe", import.meta.url).pathname.slice(1).replaceAll("/", "\\"),
);

/** Width and height of a PNG or JPEG. */
function imageSize(img: Buffer): { width: number; height: number } {
  if (img[0] === 0x89) return { width: img.readUInt32BE(16), height: img.readUInt32BE(20) };
  // JPEG: walk the segments to the first start-of-frame marker.
  let i = 2;
  while (i + 9 < img.length) {
    const marker = img[i + 1];
    const len = img.readUInt16BE(i + 2);
    if (marker >= 0xc0 && marker <= 0xc3) {
      return { height: img.readUInt16BE(i + 5), width: img.readUInt16BE(i + 7) };
    }
    i += 2 + len;
  }
  throw new Error("unknown image format");
}

// Claude's documented estimate for image input: tokens ≈ width * height / 750.
const imageTokens = (img: Buffer) => {
  const { width, height } = imageSize(img);
  return Math.round((width * height) / 750);
};

type Tally = { calls: number; images: number; image_tokens: number; text_chars: number; ms: number };

/** Counts what one flow costs an agent. */
class Meter {
  calls = 0;
  images = 0;
  imageTokens = 0;
  textChars = 0;
  private readonly vink: Vink;
  constructor(vink: Vink) {
    this.vink = vink;
  }
  async call(tool: string, args: object = {}): Promise<ToolResult> {
    this.calls++;
    const r = await this.vink.call(tool, args);
    this.images += r.images.length;
    this.imageTokens += r.images.reduce((n, img) => n + imageTokens(img), 0);
    this.textChars += r.text.length;
    return r;
  }
}

async function measure(vink: Vink, flow: (m: Meter) => Promise<void>): Promise<Tally> {
  const m = new Meter(vink);
  const t0 = performance.now();
  await flow(m);
  return {
    calls: m.calls,
    images: m.images,
    image_tokens: m.imageTokens,
    text_chars: m.textChars,
    ms: Math.round(performance.now() - t0),
  };
}

const median = (xs: number[]) => [...xs].sort((a, b) => a - b)[Math.floor(xs.length / 2)];

function summarize(tallies: Tally[]): Tally {
  const pick = (k: keyof Tally) => median(tallies.map((t) => t[k]));
  return {
    calls: pick("calls"),
    images: pick("images"),
    image_tokens: pick("image_tokens"),
    text_chars: pick("text_chars"),
    ms: pick("ms"),
  };
}

const pct = (before: number, after: number) =>
  before === 0 ? null : Math.round((1 - after / before) * 100);

type Scenario = {
  task: string;
  setup?: (vink: Vink) => Promise<void>;
  before: (m: Meter) => Promise<void>;
  after: (m: Meter) => Promise<void>;
  cleanup: (vink: Vink) => Promise<void>;
};

const TEXT = [
  "Informe de prueba de vink E3",
  "Línea con acentos: canción, pingüino, árbol.",
  "Pasos: abrir, escribir, comprobar.",
  "Fin del informe.",
].join("\n");

const notepadTarget = { process: "notepad.exe" };

const notepad: Scenario = {
  task: "Open Notepad, replace its text with four lines and check they are shown",
  before: async (m) => {
    await m.call("vink_launch", { exe: "notepad.exe", wait_process: "notepad.exe" });
    await m.call("vink_wait_window", notepadTarget);
    await m.call("vink_screenshot", notepadTarget);
    await m.call("vink_key", { ...notepadTarget, keys: ["Ctrl+A", "Delete"] });
    await m.call("vink_type", { ...notepadTarget, text: TEXT });
    await m.call("vink_screenshot", notepadTarget);
  },
  after: async (m) => {
    await m.call("vink_launch", { exe: "notepad.exe", wait_process: "notepad.exe" });
    await m.call("vink_act", {
      ...notepadTarget,
      steps: [
        { do: "wait_window" },
        { do: "key", keys: ["Ctrl+A", "Delete"] },
        { do: "paste", text: TEXT },
        { do: "wait", until: "stable", quiet_ms: 300 },
      ],
    });
    const seen = await m.call("vink_observe", notepadTarget);
    if (!seen.text.includes("pingüino")) throw new Error("vink_observe did not report the pasted text");
  },
  cleanup: async (vink) => {
    await vink.call("vink_kill", { process: "notepad.exe" }).catch(() => undefined);
  },
};

const dx11Target = { process: "dx11-spin.exe" };

const dx11: Scenario = {
  task: "Launch a D3D11 app, wait for its first frame, press a key, click, and check each reaction",
  before: async (m) => {
    await m.call("vink_launch", { exe: dx11Exe, wait_process: "dx11-spin.exe", timeout_ms: 15000 });
    await m.call("vink_wait_window", dx11Target);
    await m.call("vink_screenshot", dx11Target);
    await m.call("vink_key", { ...dx11Target, keys: ["Space"] });
    await m.call("vink_screenshot", dx11Target);
    await m.call("vink_click", { ...dx11Target, x: 640, y: 350 });
    await m.call("vink_screenshot", dx11Target);
  },
  after: async (m) => {
    await m.call("vink_launch", { exe: dx11Exe, wait_process: "dx11-spin.exe", timeout_ms: 15000 });
    await m.call("vink_act", {
      ...dx11Target,
      screenshot: true,
      steps: [
        { do: "wait_window" },
        { do: "wait", until: "non_black" },
        { do: "key", keys: ["Space"] },
        { do: "wait", until: "changed" },
        { do: "click", x: 640, y: 350 },
        { do: "wait", until: "changed" },
      ],
    });
  },
  cleanup: async (vink) => {
    await vink.call("vink_kill", { process: "dx11-spin.exe" }).catch(() => undefined);
  },
};

// A throwaway profile shaped like a real project: a deploy that copies files
// and runs a command, a launcher that writes a log and starts the app.
function verifyProfile(): { profile: string; dir: string } {
  const dir = mkdtempSync(join(tmpdir(), "vink-e3-"));
  const fwd = (p: string) => p.replaceAll("\\", "/");
  const log = fwd(join(dir, "app.log"));
  const src = join(dir, "src");
  const dst = join(dir, "dst");
  mkdirSync(src);
  mkdirSync(dst);
  writeFileSync(join(src, "app.txt"), "build output\n");
  const profile = join(dir, "e3verify.toml");
  writeFileSync(
    profile,
    `[app]
name = "e3verify"
launch_exe = 'C:\\Windows\\System32\\cmd.exe'
args = ["/c", "echo starting>>${log} & echo ERROR loading texture x.png>>${log} & start notepad.exe ${fwd(join(dst, "app.txt"))}"]
target_process = "notepad.exe"
hide_rdp = false
stop_processes = ["notepad.exe"]

[logs]
files = ['${log}']

[[deploy]]
from = '${fwd(src)}'
to = '${fwd(dst)}'

[[deploy]]
run = "echo deploy step ok"
shell = "cmd"
`,
  );
  return { profile: fwd(profile), dir };
}

let verifyDir = "";
let verifyPath = "";

const verify: Scenario = {
  task: "After a code change: deploy, restart, wait for the window, check the screen, logs and process",
  setup: async () => {
    if (!verifyPath) ({ profile: verifyPath, dir: verifyDir } = verifyProfile());
    // Each flow starts from a changed build, so deploy has work to do.
    writeFileSync(join(verifyDir, "src", "app.txt"), `build ${Date.now()}\n`);
  },
  before: async (m) => {
    await m.call("vink_deploy", { profile: verifyPath });
    await m.call("vink_run", { profile: verifyPath, restart: true });
    await m.call("vink_wait_window", { profile: verifyPath });
    await m.call("vink_screenshot", { profile: verifyPath });
    await m.call("vink_logs", { profile: verifyPath, tail: 40 });
    await m.call("vink_process_status", { profile: verifyPath });
  },
  after: async (m) => {
    const r = await m.call("vink_verify_change", { profile: verifyPath });
    if (!r.text.includes("ERROR loading texture")) throw new Error("vink_verify_change did not report the log error");
  },
  cleanup: async (vink) => {
    await vink.call("vink_stop", { profile: verifyPath }).catch(() => undefined);
  },
};

// The game's own profile, pointed at --fl27-exe.
let fl27Path = "";

function fl27Profile(): string {
  const dir = mkdtempSync(join(tmpdir(), "vink-e3-fl27-"));
  const home = fl27Exe.replace(/[\\/][^\\/]+$/, "");
  const profile = join(dir, "fl27.toml");
  writeFileSync(
    profile,
    `[app]
name = "fl27"
launch_exe = '${fl27Exe}'
working_dir = '${home}'
target_process = "FL_2027.exe"
wait_timeout_ms = 60000
hide_rdp = true
elevated = true
stop_processes = ["FL_2027.exe", "sider.exe", "FL 2027 start.exe"]

[capture]
client_area = true

[logs]
files = ['${home}\\SiderAddons\\sider.log']
`,
  );
  cleanupDirs.push(dir);
  return profile.replaceAll("\\", "/");
}

const cleanupDirs: string[] = [];

const fl27: Scenario = {
  task: "Restart the game after a mod change and check its first screen, logs and processes",
  setup: async () => {
    if (!fl27Path) fl27Path = fl27Profile();
  },
  before: async (m) => {
    await m.call("vink_run", { profile: fl27Path, restart: true });
    await m.call("vink_wait_window", { profile: fl27Path, timeout_ms: 60000 });
    // Without a visual wait an agent sleeps blind; E0 used 15 s to reach
    // the first screen.
    await new Promise((r) => setTimeout(r, 15000));
    await m.call("vink_screenshot", { profile: fl27Path });
    await m.call("vink_logs", { profile: fl27Path, tail: 40 });
    await m.call("vink_process_status", { profile: fl27Path });
  },
  after: async (m) => {
    const r = await m.call("vink_verify_change", { profile: fl27Path, timeout_ms: 60000 });
    // The report may be followed by other text parts, so data can be empty.
    if (!/"ok":\s*true/.test(r.text)) throw new Error(`vink_verify_change reported problems: ${r.text.slice(0, 300)}`);
  },
  cleanup: async (vink) => {
    if (fl27Path) await vink.call("vink_stop", { profile: fl27Path }).catch(() => undefined);
  },
};

async function main() {
  const vink = await Vink.start({ exe });
  const report: Record<string, unknown> = { date: new Date().toISOString(), runs };
  try {
    const status: any = (await vink.status()).data;
    report.agent = { elevated: status?.agent?.elevated, version: status?.agent?.vink_version };
    const all: Record<string, Scenario> = { notepad, dx11, verify, fl27 };
    for (const name of scenarios) {
      const s = all[name];
      if (!s) throw new Error(`unknown scenario ${name}`);
      const before: Tally[] = [];
      const after: Tally[] = [];
      try {
        await s.cleanup(vink);
        for (let i = 0; i < runs; i++) {
          for (const [flow, out] of [
            [s.before, before],
            [s.after, after],
          ] as const) {
            await s.setup?.(vink);
            out.push(await measure(vink, flow));
            await s.cleanup(vink);
          }
        }
        const b = summarize(before);
        const a = summarize(after);
        report[name] = {
          task: s.task,
          before: b,
          after: a,
          reduction_pct: {
            calls: pct(b.calls, a.calls),
            image_tokens: pct(b.image_tokens, a.image_tokens),
            ms: pct(b.ms, a.ms),
          },
        };
      } catch (e) {
        await s.cleanup(vink);
        report[name] = { skipped: e instanceof Error ? e.message : String(e) };
      }
    }
  } finally {
    await vink.close();
    if (verifyDir) rmSync(verifyDir, { recursive: true, force: true });
    for (const d of cleanupDirs) rmSync(d, { recursive: true, force: true });
  }
  console.log(JSON.stringify(report, null, 2));
}

await main();
