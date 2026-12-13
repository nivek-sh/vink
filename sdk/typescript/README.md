# vink SDK for TypeScript

Drives [vink](../../README.md) from Node.js. It starts `vink mcp` and calls its tools, so you get every vink capability (screenshots with diff, OCR, UI Automation, input with `observe`, profiles) with the same security checks as the CLI.

```ts
import { Vink } from "@vink/sdk";

const vink = await Vink.start();               // `vink` on PATH, or { exe: "C:\...\vink.exe" }
await vink.run("notepad", { restart: true });
await vink.key(["Ctrl+N"], { process: "notepad.exe" });  // a new tab: Notepad reopens your last session
await vink.type("hello from vink", { process: "notepad.exe" });
const found = await vink.ocr({ process: "notepad.exe", client_area: true, find: "hello" });
const shot = await vink.screenshot({ process: "notepad.exe", diff: true });
// shot.images[0] is a PNG Buffer (absent when nothing changed)
await vink.clickText("File", { process: "notepad.exe" });
await vink.close();
```

Every tool is also available through `vink.call("vink_<tool>", args)`; `vink.tools()` lists them with their schemas. A tool error throws `VinkError`; its `code` (`timeout`, `stale_frame`, `person_in_control`...) tells some of them apart.

Requires Node.js 18 or later and vink installed. Build with `npm run build`; `npm test` runs against `VINK_EXE` (default `vink`) without needing a Child Session.
