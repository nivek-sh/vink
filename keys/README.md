# Release signing keys

`minisign.pub` is the public key that official vink builds embed (see `build.rs`).
`vink update` refuses a release whose `SHA256SUMS.txt.minisig` is missing or
does not verify against it.

Until `minisign.pub` exists, builds embed no key and only the SHA-256 checksum
is checked. To start signing releases:

```powershell
cargo run -p vink-release -- keygen $env:TEMP\vink-keys
gh secret set MINISIGN_SECRET_KEY < $env:TEMP\vink-keys\minisign.key
Copy-Item $env:TEMP\vink-keys\minisign.pub keys\minisign.pub
Remove-Item -Recurse $env:TEMP\vink-keys   # never commit the secret key
```

Commit `keys/minisign.pub`. The release workflow then signs `SHA256SUMS.txt`
and fails if the secret is missing.
