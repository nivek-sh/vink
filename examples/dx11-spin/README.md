# dx11-spin

A small Direct3D 11 app used as a vink benchmark and test target (roadmap v2, scenario `dx11`).

Everything it draws depends only on the frame number or on input, so tests can check it:

- the background hue cycles and a white square bounces;
- 24 cells at the bottom show the frame number in binary (white = 1, least significant bit on the left);
- the arrow keys move a green square;
- a left click draws a red cross at the click, in client pixels;
- the title shows `frame`, `fps`, `player`, `click` and `input` (inputs received). It is refreshed every 30 frames and on the first frame after each key press or click.

Escape closes it. `--width` and `--height` set the client size (default 1280×720).

Oracle test switches (for verifying crash forensics, hang detection, `OutputDebugString`, and performance metrics):

- `--crash-after-ms <N>` / `--crash-after-frames <N>`: loads `crash_mod.dll` (built alongside `dx11-spin.exe`, or `--crash-dll <PATH>`) and triggers an access violation inside it (`--crash-addr <HEX>` sets the address, default `0x0`).
- `--hang-after-ms <N>` (`--hang-duration-ms <M>`, default 60000; `0` = forever): freezes the UI thread without pumping messages so `IsHungAppWindow` triggers.
- `--debug-log <TEXT>` (`--debug-every-frames <N>`, default 60): emits `OutputDebugStringW` at startup and periodically.
- `--frame-delay-ms <N>`: sleeps `N` ms per frame (via `crash_mod.dll` when present) to test FPS deltas.
- `--stop-present-after-ms <N>`: stops calling `Present()` while continuing to pump messages (tests "app stopped presenting" without hanging).
- `--still`: nothing moves by itself, so the picture depends on input only.
- `--respond-after-ms <N>`: shows what an input did `N` ms later, as a copy that loads more slowly would.
- `--differ-from-input <N>`: draws a blue block from the `N`-th input on, as a build with a bug would. With the two above, it tests `vink shadow`.
- `--fail-on-starts <LIST>` (`--starts-file <PATH>`): the crash or hang above happens only in these starts, such as `2,5`, to test `vink repeat`. The file counts the starts. Keep it out of the folders that an instance has of its own, or each one counts for itself.

For the demo of two builds ([examples/demo](../demo/README.md)):

- `--mod <FILE>`: loads a mod (`demo-mod`, built only on request), from the app's folder unless the path is absolute. The app tells it each move of the green square, draws the right edge of its map as a grey line, and ends the title with `mod build N`. Without `--mod` nothing changes.

`--form` opens a plain window with controls instead of the animation, to test what finds things in an app (`vink record to-scenario --learn`). It has a field named "Name", a button, the painted text "Play level" and a drawing, and a line at the bottom says what it did last. The button writes what the field has in that line.

- `--form-button <TEXT>`: what the button says (default "Save").
- `--form-offset <PX>`: moves everything in the window right and down.
- `--left <PX>` and `--top <PX>`: where the window opens.

```powershell
cargo build --release --manifest-path examples/dx11-spin/Cargo.toml --target-dir target
vink launch target\release\dx11-spin.exe
node bench/baseline.ts --scenarios dx11
```

An elevated agent only launches allowed executables, pinned by SHA-256, so allow it again after each rebuild.
