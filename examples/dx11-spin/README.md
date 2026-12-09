# dx11-spin

A small Direct3D 11 app used as a vink benchmark and test target (roadmap v2, scenario `dx11`).

Everything it draws depends only on the frame number or on input, so tests can check it:

- the background hue cycles and a white square bounces;
- 24 cells at the bottom show the frame number in binary (white = 1, least significant bit on the left);
- the arrow keys move a green square;
- a left click draws a red cross at the click, in client pixels;
- the title shows `frame`, `fps`, `player`, `click` and `input` (inputs received). It is refreshed every 30 frames and on the first frame after each key press or click.

Escape closes it. `--width` and `--height` set the client size (default 1280×720).

```powershell
cargo build --release --manifest-path examples/dx11-spin/Cargo.toml --target-dir target
vink launch target\release\dx11-spin.exe
node bench/baseline.ts --scenarios dx11
```

An elevated agent only launches allowed executables, pinned by SHA-256, so allow it again after each rebuild.
