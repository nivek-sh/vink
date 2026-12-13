// Runs against a built vink.exe without a Child Session:
//   $env:VINK_EXE = "..\..\target\debug\vink.exe"; npm test
import { test } from "node:test";
import assert from "node:assert/strict";
import { fileURLToPath } from "node:url";
import { Vink, VinkError } from "../src/index.ts";

const exe = process.env.VINK_EXE ?? "vink";
const logo = fileURLToPath(new URL("../../../assets/vink.png", import.meta.url));

test("lists tools and calls one", async () => {
  const vink = await Vink.start({ exe });
  try {
    const tools = await vink.tools();
    assert.ok(tools.some((t) => t.name === "vink_screenshot"));
    const res = await vink.diff(logo, logo);
    assert.equal((res.data as any).matches, true);
  } finally {
    await vink.close();
  }
});

test("tool errors become VinkError", async () => {
  const vink = await Vink.start({ exe });
  try {
    await assert.rejects(vink.call("vink_click", { x: "left", y: 1 }), VinkError);
  } finally {
    await vink.close();
  }
});

/** A Vink that gets these answers, and the calls it made. */
function answering(...results: object[]) {
  const vink = Object.create(Vink.prototype) as Vink;
  const calls: any[] = [];
  (vink as any).request = async (_method: string, params: object) => {
    // As it travels: what is undefined is not sent.
    calls.push(JSON.parse(JSON.stringify(params)));
    return results.shift();
  };
  return { vink, calls };
}

const said = (data: object, ...more: object[]) => ({
  content: [{ type: "text", text: JSON.stringify(data) }, ...more],
  isError: false,
});
const image = { type: "image", data: "AAEC", mimeType: "image/png" };

test("an answer with an image has data", async () => {
  const { vink } = answering(said({ met: true, screenshot: { path: "x.png" } }, image));
  const result = await vink.call("vink_wait_visual", { condition: "stable", screenshot: true });
  assert.deepEqual(result.data, { met: true, screenshot: { path: "x.png" } });
  assert.deepEqual([...result.images[0]], [0, 1, 2]);
});

test("an older vink may add a second text", async () => {
  const { vink } = answering(said({ met: true }, image, { type: "text", text: "{}" }));
  const result = await vink.call("vink_wait_visual", { condition: "stable" });
  assert.deepEqual(result.data, { met: true });
});

test("an error says its code", async () => {
  const content = [{ type: "text", text: "No matching event" }];
  const details = { code: "timeout", after_seq: 7 };
  const { vink } = answering(
    { content, isError: true, _meta: { "vink/error": details } },
    { content, isError: true },
  );
  await assert.rejects(vink.call("vink_wait_event"), { code: "timeout", details });
  await assert.rejects(vink.call("vink_wait_event"), { code: undefined, details: {} });
});

test("clickText clicks the window it read", async () => {
  const found = { frame_id: "7-1", matches: [{ center_x: 5, center_y: 6 }] };
  const { vink, calls } = answering(said(found), said({}));
  await vink.clickText("Save", { title: "Notes", lang: "en-US", button: "right" });
  assert.deepEqual(calls, [
    { name: "vink_ocr", arguments: { find: "Save", title: "Notes", lang: "en-US", client_area: true } },
    { name: "vink_click", arguments: { x: 5, y: 6, frame_id: "7-1", client_area: true, button: "right" } },
  ]);
});

test("window-targeting tools expose run_id and instance", async () => {
  const vink = await Vink.start({ exe });
  try {
    const tools = await vink.tools();
    const byName = new Map(tools.map((t) => [t.name, (t.inputSchema as any).properties ?? {}]));
    for (const name of ["vink_screenshot", "vink_key", "vink_click", "vink_gamepad", "vink_act"]) {
      const props = byName.get(name);
      assert.ok(props?.run_id, `${name} should declare run_id`);
      assert.ok(props?.instance, `${name} should declare instance`);
    }
    assert.ok(byName.get("vink_verify_change")?.instance, "vink_verify_change should declare instance");
    // instance without profile fails validation before contacting any agent.
    await assert.rejects(vink.screenshot({ instance: "b" }), /--profile/);
  } finally {
    await vink.close();
  }
});
