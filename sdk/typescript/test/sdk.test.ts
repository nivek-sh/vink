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
