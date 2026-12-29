
Windows and macOS warn about a downloaded file that is not signed. It is a missing publisher, not a finding about the file: verify the download, then

- **Windows:** in "Windows protected your PC" choose "More info", then "Run anyway". With Smart App Control on, an unsigned file cannot be started.
- **macOS:** open System Settings, Privacy & Security, and choose "Open Anyway", or remove the mark: `xattr -d com.apple.quarantine gatekeeper`, for the app `xattr -dr com.apple.quarantine /Applications/GateKeeper.app`.

## Verify a download

`SHA256SUMS` lists the checksum of every file, and each of these files has a build provenance attestation that the [GitHub CLI](https://cli.github.com) checks:

```sh
sha256sum --check --ignore-missing SHA256SUMS      # Linux
shasum -a 256 --check --ignore-missing SHA256SUMS  # macOS
gh attestation verify FILE --repo precedentlabs/gatekeeper
```

On Windows, compare `Get-FileHash FILE` with the line of the file in `SHA256SUMS`.

Licence: free for personal and other noncommercial use, every other use needs a [commercial licence](https://github.com/precedentlabs/gatekeeper/blob/main/COMMERCIAL.md).
