# Packaging

`update-manifests.ps1 -Tag <tag>` reads a published release's `SHA256SUMS.txt`
and writes:

- `bucket/vink.json`: the Scoop manifest. This repository doubles as a Scoop
  bucket:

  ```powershell
  scoop bucket add vink https://github.com/nivek-sh/vink
  scoop install vink/vink
  ```

  The manifest has `checkver`/`autoupdate`, so Scoop's tooling can also bump it.

- `winget/<version>/`: winget manifests (portable zip). Validate them with
  `winget validate packaging/winget/<version>` and submit them to
  [microsoft/winget-pkgs](https://github.com/microsoft/winget-pkgs), for example
  with `wingetcreate submit packaging/winget/<version>`.

Run the script after each release. `vink update` refuses to replace a Scoop or
winget installation and prints the package manager's update command instead.
Set `-License` once the project has a license; the default, `Proprietary`,
matches a repository without one.
