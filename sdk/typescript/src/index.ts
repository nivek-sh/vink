// vink SDK for TypeScript and JavaScript.
//
// Drives vink through `vink mcp` over stdio, so it gets every MCP tool
// (screenshots with diff, OCR, UI Automation, input with observe, profiles)
// and the same named-pipe checks the vink CLI does.
//
//   import { Vink } from "@vink/sdk";
//   const vink = await Vink.start();
//   await vink.run("notepad");
//   await vink.type("hello", { process: "notepad.exe" });
//   const shot = await vink.screenshot({ process: "notepad.exe" });
//   await vink.close();

import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process";
import { createInterface } from "node:readline";

export interface StartOptions {
  /** Path of vink.exe (default: `vink` on PATH). */
  exe?: string;
  /** Agent instance number (default 47291). */
  port?: number;
}

/** Window targeting shared by most tools. */
export interface Target {
  profile?: string;
  instance?: string;
  run_id?: string;
  process?: string;
  title?: string;
  hwnd?: number;
  client_area?: boolean;
}

/** The app that keys go to: its window is focused first. */
export type KeyTarget = Pick<Target, "profile" | "instance" | "run_id" | "process">;

/** What vink_click takes next to the point. */
export interface ClickOptions {
  button?: "left" | "right" | "middle" | "x1" | "x2";
  double?: boolean;
  hold_ms?: number;
  observe?: boolean;
  observe_ms?: number;
}

export interface ToolResult {
  /** Text parts joined. */
  text: string;
  /** What the tool answered, parsed as JSON. */
  data: unknown;
  /** Images returned by the tool (PNG or JPEG). */
  images: Buffer[];
}

export class VinkError extends Error {
  readonly tool: string;
  /** Such as `timeout`, `stale_frame` or `person_in_control`. Most errors have none. */
  readonly code?: string;
  /** What vink says of the error for a program, such as `after_seq` of vink_wait_event. */
  readonly details: { code?: string; after_seq?: number };
  constructor(tool: string, message: string, details: { code?: string; after_seq?: number } = {}) {
    super(`${tool}: ${message}`);
    this.name = "VinkError";
    this.tool = tool;
    this.details = details;
    this.code = details.code;
  }
}

type Pending = { resolve: (v: any) => void; reject: (e: Error) => void };

const META = {
  "io.modelcontextprotocol/protocolVersion": "2026-07-28",
  "io.modelcontextprotocol/clientCapabilities": {},
};

export class Vink {
  private readonly child: ChildProcessWithoutNullStreams;
  private readonly pending = new Map<number, Pending>();
  private nextId = 1;
  private exited: Error | undefined;

  private constructor(child: ChildProcessWithoutNullStreams) {
    this.child = child;
    const lines = createInterface({ input: child.stdout });
    lines.on("line", (line) => this.onLine(line));
    child.on("exit", (code) => {
      this.exited = new Error(`vink mcp exited with code ${code}`);
      for (const p of this.pending.values()) p.reject(this.exited);
      this.pending.clear();
    });
  }

  /** Starts `vink mcp` and checks that it speaks MCP 2026-07-28. */
  static async start(opts: StartOptions = {}): Promise<Vink> {
    const args = opts.port ? ["--port", String(opts.port), "mcp"] : ["mcp"];
    const child = spawn(opts.exe ?? "vink", args, {
      stdio: ["pipe", "pipe", "pipe"],
      // `tools()` is for programs, not for a model's context.
      env: { ...process.env, VINK_MCP_TOOLS: "all" },
    });
    const vink = new Vink(child);
    await new Promise<void>((resolve, reject) => {
      child.once("spawn", () => resolve());
      child.once("error", reject);
    });
    // MCP 2026-07-28 has no handshake: discovery only checks that the
    // server speaks this revision.
    await vink.request("server/discover");
    return vink;
  }

  private onLine(line: string): void {
    if (!line.trim()) return;
    let msg: any;
    try {
      msg = JSON.parse(line);
    } catch {
      return;
    }
    const p = this.pending.get(msg.id);
    if (!p) return;
    this.pending.delete(msg.id);
    if (msg.error) p.reject(new Error(msg.error.message ?? "JSON-RPC error"));
    else p.resolve(msg.result);
  }

  private send(msg: object): void {
    if (this.exited) throw this.exited;
    this.child.stdin.write(JSON.stringify(msg) + "\n");
  }


  private request(method: string, params: object = {}): Promise<any> {
    const id = this.nextId++;
    // Stateless MCP: every request names its protocol revision.
    const withMeta = { ...params, _meta: META };
    return new Promise((resolve, reject) => {
      this.pending.set(id, { resolve, reject });
      try {
        this.send({ jsonrpc: "2.0", id, method, params: withMeta });
      } catch (e) {
        this.pending.delete(id);
        reject(e as Error);
      }
    });
  }

  /** Names and schemas of every vink tool. */
  async tools(): Promise<{ name: string; description: string; inputSchema: object }[]> {
    return (await this.request("tools/list")).tools;
  }

  /** Calls any vink MCP tool. Throws VinkError when the tool reports an error. */
  async call(tool: string, args: object = {}): Promise<ToolResult> {
    const result = await this.request("tools/call", { name: tool, arguments: args });
    const content: any[] = result.content ?? [];
    const texts: string[] = content.filter((c) => c.type === "text").map((c) => c.text);
    const text = texts.join("\n");
    if (result.isError) throw new VinkError(tool, text, result._meta?.["vink/error"]);
    let data: unknown = undefined;
    try {
      // One text is all there is; vink before 0.1.0-alpha.17 could add another.
      data = JSON.parse(texts[0] ?? "");
    } catch {
      data = undefined;
    }
    const images = content
      .filter((c) => c.type === "image")
      .map((c) => Buffer.from(c.data, "base64"));
    return { text, data, images };
  }

  status() {
    return this.call("vink_status");
  }
  doctor() {
    return this.call("vink_doctor");
  }
  up(args: { profile?: string; width?: number; height?: number; repair?: boolean } = {}) {
    return this.call("vink_up", args);
  }
  run(
    profile: string,
    args: {
      restart?: boolean;
      deploy?: boolean;
      instance?: string;
      fresh?: boolean;
      vram?: "warn" | "refuse" | "off";
      handover_ms?: number;
    } = {},
  ) {
    return this.call("vink_run", { profile, ...args });
  }
  stop(profile: string) {
    return this.call("vink_stop", { profile });
  }
  launch(exe: string, args: { args?: string[]; wait_process?: string; hide_rdp?: boolean; steam?: boolean } = {}) {
    return this.call("vink_launch", { exe, ...args });
  }
  exec(command: string, args: { shell?: "auto" | "pwsh" | "powershell" | "cmd"; cwd?: string } = {}) {
    return this.call("vink_exec", { command, ...args });
  }
  windows(all = false) {
    return this.call("vink_windows", { all });
  }
  /** Screenshot; with `diff`, only the region changed since the last one. */
  screenshot(target: Target & { diff?: boolean; max_width?: number; out_path?: string } = {}) {
    return this.call("vink_screenshot", target);
  }
  click(x: number, y: number, target: Omit<Target, "title"> & ClickOptions & { frame_id?: string } = {}) {
    return this.call("vink_click", { x, y, ...target });
  }
  key(keys: string[], target: KeyTarget & { observe?: boolean } = {}) {
    return this.call("vink_key", { keys, ...target });
  }
  type(text: string, target: KeyTarget & { observe?: boolean } = {}) {
    return this.call("vink_type", { text, ...target });
  }
  scroll(delta: number, target: Omit<Target, "title"> & { x?: number; y?: number } = {}) {
    return this.call("vink_scroll", { delta, ...target });
  }
  ocr(target: Target & { find?: string; lang?: string; image_path?: string } = {}) {
    return this.call("vink_ocr", target);
  }
  uiTree(target: Omit<Target, "client_area"> & { name?: string; control_type?: string } = {}) {
    return this.call("vink_ui_tree", target);
  }
  uiAct(target: Omit<Target, "client_area"> & { name?: string; control_type?: string; action?: "invoke" | "click" | "focus" | "set_value"; value?: string }) {
    return this.call("vink_ui_act", target);
  }
  diff(expected: string, actual: string, args: { threshold?: number; masks?: string[]; max_ratio?: number } = {}) {
    return this.call("vink_diff", { expected, actual, ...args });
  }

  /** Finds `text` with OCR and clicks its center. Throws when it is not on screen. */
  async clickText(text: string, args: Target & ClickOptions & { lang?: string } = {}): Promise<ToolResult> {
    const { title, lang, button, double, hold_ms, observe, observe_ms, ...rest } = args;
    const target = { ...rest, client_area: args.client_area ?? true };
    const found: any = (await this.ocr({ ...target, title, lang, find: text })).data;
    const m = found?.matches?.[0];
    if (!m) throw new VinkError("clickText", `'${text}' is not on screen`);
    // The frame says which window was read, also when a title chose it.
    const how = { button, double, hold_ms, observe, observe_ms, frame_id: found.frame_id };
    return this.click(m.center_x, m.center_y, { ...target, ...how });
  }

  /** Stops the `vink mcp` process. The session keeps running. */
  async close(): Promise<void> {
    if (this.exited) return;
    this.child.stdin.end();
    await new Promise<void>((resolve) => {
      const timer = setTimeout(() => {
        this.child.kill();
        resolve();
      }, 2000);
      this.child.once("exit", () => {
        clearTimeout(timer);
        resolve();
      });
    });
  }
}
