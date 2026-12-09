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
