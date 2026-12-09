// Baseline measurements for roadmap v2 (stage E0.3).
//
// Drives vink the way an agent does, through `vink mcp`, and prints a JSON
// report. Scenarios whose app cannot be launched (for example because an
// elevated agent only allows other apps) are reported as skipped with the
// reason, so the same script can be rerun later and compared.
//
//   node bench/baseline.ts [--exe <vink.exe>] [--runs 30] [--scenarios desktop,notepad,fl27]
//
// Requires Node 22.6+ (runs TypeScript directly) and a running session (`vink up`).

import { Vink, VinkError } from "../sdk/typescript/src/index.ts";

type Stats = { n: number; p50: number; p95: number; min: number; max: number; mean: number };

function stats(xs: number[]): Stats | null {
  if (xs.length === 0) return null;
  const s = [...xs].sort((a, b) => a - b);
  const q = (p: number) => s[Math.min(s.length - 1, Math.ceil(p * s.length) - 1)];
  const r = (v: number) => Math.round(v * 10) / 10;
  return {
    n: s.length,
    p50: r(q(0.5)),
    p95: r(q(0.95)),
    min: r(s[0]),
    max: r(s[s.length - 1]),
    mean: r(s.reduce((a, b) => a + b, 0) / s.length),
  };
}

function pngSize(png: Buffer): { width: number; height: number } {
  return { width: png.readUInt32BE(16), height: png.readUInt32BE(20) };
}

// Claude's documented estimate for image input: tokens ≈ width * height / 750.
function imageTokens(w: number, h: number): number {
  return Math.round((w * h) / 750);
}

function arg(name: string, fallback: string): string {
  const i = process.argv.indexOf(`--${name}`);
  return i >= 0 && process.argv[i + 1] ? process.argv[i + 1] : fallback;
}

const exe = arg("exe", "vink");
const runs = Number(arg("runs", "30"));
const scenarios = arg("scenarios", "desktop,notepad,fl27").split(",");

const sleep = (ms: number) => new Promise((r) => setTimeout(r, ms));

async function timed<T>(f: () => Promise<T>): Promise<{ ms: number; value: T }> {
  const t0 = performance.now();
  const value = await f();
  return { ms: performance.now() - t0, value };
}

/** Screenshot latency, size and token cost for one target and option set. */
async function captureSeries(vink: Vink, label: string, args: Record<string, unknown>) {
  const ms: number[] = [];
  const bytes: number[] = [];
  let dims = { width: 0, height: 0 };
  let method = "";
  let native: unknown = undefined;
  const nonBlack: number[] = [];
  await vink.call("vink_screenshot", args); // warm-up
  for (let i = 0; i < runs; i++) {
    const { ms: t, value } = await timed(() => vink.call("vink_screenshot", args));
    ms.push(t);
    if (value.images[0]) {
      bytes.push(value.images[0].length);
      dims = pngSize(value.images[0]);
    }
    const d = value.data as any;
    method = d?.capture?.method_used ?? method;
    if (typeof d?.capture?.non_black_ratio === "number") nonBlack.push(d.capture.non_black_ratio);
    native = d?.capture?.orig_width ?? native;
  }
  return {
    label,
    args,
    latency_ms: stats(ms),
    image: { ...dims, mean_png_bytes: stats(bytes)?.mean ?? 0, tokens_per_image: imageTokens(dims.width, dims.height) },
    method_used: method,
    native_width: native,
    mean_non_black_ratio: stats(nonBlack)?.mean ?? null,
  };
}

/** Steady-state cost of diff screenshots when nothing changes. */
async function diffSeries(vink: Vink, label: string, args: Record<string, unknown>) {
  const ms: number[] = [];
  let withImage = 0;
  await vink.call("vink_screenshot", { ...args, diff: true }); // baseline frame
  for (let i = 0; i < runs; i++) {
    const { ms: t, value } = await timed(() => vink.call("vink_screenshot", { ...args, diff: true }));
    ms.push(t);
    if (value.images.length > 0) withImage++;
  }
  return { label, latency_ms: stats(ms), calls_returning_image: withImage, runs };
}

async function desktop(vink: Vink) {
  const status = (await vink.call("vink_status")).data as any;
  const w = status?.agent?.screen_width;
  return {
    screen: `${w}x${status?.agent?.screen_height}`,
    series: [
      await captureSeries(vink, "auto, default max_width", {}),
      await captureSeries(vink, "auto, native width", { max_width: w }),
      await captureSeries(vink, "dxgi, native width", { method: "dxgi", max_width: w }),
      await captureSeries(vink, "gdi, native width", { method: "gdi", max_width: w }),
    ],
    diff_static: await diffSeries(vink, "diff, nothing changing", {}),
  };
}

/** How far a click lands when the agent uses coordinates from the downscaled image. */
function coordinateError(nativeW: number, imageW: number, clickXInImage: number) {
  const scale = nativeW / imageW;
  return { scale: Math.round(scale * 1000) / 1000, miss_px_at_x: Math.round(clickXInImage * (scale - 1)) };
}

async function notepad(vink: Vink) {
  const target = { process: "notepad.exe", client_area: true };
  await vink.call("vink_run", { profile: "notepad", restart: true });
  await vink.call("vink_wait_window", { ...target, timeout_ms: 15000 });
  await vink.call("vink_key", { ...target, keys: ["Ctrl+N"] });
  await sleep(500);

  // Input → first changed frame: type one character, then poll diff screenshots.
  const toFrame: number[] = [];
  let timeouts = 0;
  await vink.call("vink_screenshot", { ...target, diff: true });
  for (let i = 0; i < Math.min(runs, 20); i++) {
    const t0 = performance.now();
    await vink.call("vink_type", { ...target, text: "x" });
    let seen = false;
    while (performance.now() - t0 < 2000) {
      const r = await vink.call("vink_screenshot", { ...target, diff: true });
      if (r.images.length > 0) {
        seen = true;
        break;
      }
    }
    if (seen) toFrame.push(performance.now() - t0);
    else timeouts++;
  }

  // Same, with one call: vink_type + observe.
  const observe: number[] = [];
  for (let i = 0; i < Math.min(runs, 10); i++) {
    const { ms } = await timed(() => vink.call("vink_type", { ...target, text: "y", observe: true }));
    observe.push(ms);
  }

  const full = await captureSeries(vink, "window, default max_width", target);
  const nativeShot = await vink.call("vink_screenshot", { ...target, max_width: 10000 });
  const nativeW = nativeShot.images[0] ? pngSize(nativeShot.images[0]).width : 0;

  await vink.call("vink_key", { ...target, keys: ["Ctrl+A", "Delete"] });
  await vink.call("vink_kill", { process: "notepad.exe" });

  return {
    input_to_changed_frame_ms: stats(toFrame),
    input_to_changed_frame_timeouts: timeouts,
    type_with_observe_ms: stats(observe),
    capture: full,
    coordinates: {
      native_width: nativeW,
      image_width: full.image.width,
      ...coordinateError(nativeW, full.image.width || nativeW, Math.round((full.image.width || 0) * 0.75)),
      note: "miss_px_at_x is the horizontal error of a click at 75% of the image width when image coordinates are sent as window coordinates (input.rs adds raw x/y to the window rect).",
    },
  };
}

// With --fl27-exe, launch that executable directly (for an install outside the
// profile's path); otherwise use the fl27 profile.
const fl27Exe = arg("fl27-exe", "");

async function fl27(vink: Vink) {
  const target = { process: "FL_2027.exe", client_area: true, max_width: 1280 };
  const start = fl27Exe
    ? () =>
        vink.call("vink_launch", {
          exe: fl27Exe,
          cwd: fl27Exe.replace(/[\\/][^\\/]+$/, ""),
          hide_rdp: true,
          wait_process: "FL_2027.exe",
          timeout_ms: 60000,
        })
    : () => vink.call("vink_run", { profile: "fl27", restart: true });
  const { ms: launch } = await timed(start);
  const { ms: windowMs } = await timed(() => vink.call("vink_wait_window", { process: "FL_2027.exe", timeout_ms: 60000 }));
  await sleep(15000); // let the game reach its first screen
  const native = await captureSeries(vink, "game window, native width", target);
  const scaled = await captureSeries(vink, "game window, default max_width", { process: "FL_2027.exe", client_area: true });
  const dxgi = await captureSeries(vink, "game window, dxgi", { ...target, method: "dxgi" });
  const diff = await diffSeries(vink, "game window, diff", target);
  for (const p of ["FL_2027.exe", "sider.exe", "FL 2027 start.exe"]) {
    await vink.call("vink_kill", { process: p }).catch(() => undefined);
  }
  return { launch_call_ms: Math.round(launch), wait_window_ms: Math.round(windowMs), capture: [native, scaled, dxgi], diff };
}

async function main() {
  const { ms: startMs, value: vink } = await timed(() => Vink.start({ exe }));
  const report: Record<string, unknown> = {
    date: new Date().toISOString(),
    runs,
    mcp_start_ms: Math.round(startMs),
  };
  try {
    const status = (await vink.call("vink_status")).data as any;
    report.agent = {
      version: status?.agent?.vink_version,
      elevated: status?.agent?.elevated,
      launch_restricted: status?.agent?.launch_restricted,
      gpu: status?.agent?.gpu_adapters?.[0],
    };
    const all: Record<string, (v: Vink) => Promise<unknown>> = { desktop, notepad, fl27 };
    for (const name of scenarios) {
      const run = all[name];
      if (!run) continue;
      try {
        report[name] = await run(vink);
      } catch (e) {
        report[name] = { skipped: e instanceof VinkError || e instanceof Error ? e.message : String(e) };
      }
    }
  } finally {
    await vink.close();
  }
  console.log(JSON.stringify(report, null, 2));
}

main().catch((e) => {
  console.error(e);
  process.exit(1);
});
