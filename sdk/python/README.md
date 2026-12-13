# vink SDK for Python

Drives [vink](../../README.md) from Python. It starts `vink mcp` and calls its tools, so you get every vink capability (screenshots with diff, OCR, UI Automation, input with `observe`, profiles) with the same security checks as the CLI. No dependencies beyond the standard library.

```python
from vink_sdk import Vink

with Vink() as vink:                      # `vink` on PATH, or Vink(exe=r"C:\...\vink.exe")
    vink.run("notepad", restart=True)
    vink.key(["Ctrl+N"], process="notepad.exe")   # a new tab: Notepad reopens your last session
    vink.type("hello from vink", process="notepad.exe")
    found = vink.ocr(process="notepad.exe", client_area=True, find="hello").data
    shot = vink.screenshot(process="notepad.exe", diff=True)
    # shot.images[0] is PNG bytes (absent when nothing changed)
    vink.click_text("File", process="notepad.exe")
```

Every tool is also available through `vink.call("vink_<tool>", **args)`; `vink.tools()` lists them with their schemas. A tool error raises `VinkError`; its `code` (`timeout`, `stale_frame`, `person_in_control`...) tells some of them apart.

Requires Python 3.9 or later and vink installed. Install with `pip install ./sdk/python`; `python -m pytest sdk/python/tests` runs against `VINK_EXE` (default `vink`) without needing a Child Session.
