# Minutus releases

## Source beta

The first beta is source-only on GitHub. Follow the [build instructions](build.md)
for a local ad hoc signed app. This is separate from the future notarised DMG and
website launch. Source users update their checkout and rebuild. Use the version
in the reviewed source release's `package.json` for its Git tag.

## Official DMG distribution

Official builds must come from a reviewed public source commit and qualified
runtime inputs. Publish versioned artefacts and metadata on `minutus.ai` with:
version, DMG, SHA-256, offline-controlled signature, public source commit, release
notes, SBOM, and model download sizes and hardware requirements.

The committed Qwen binary pin remains distinct from local public-source rebuilds.
Before promoting a rebuilt runtime, review its provenance and rerun application,
security and hardware qualification. The signing command rejects a payload that
does not match the committed reviewed artefact identity.

Use `.minutus-release.example.json` to prepare the ignored local signing config.
Developer ID certificates, provisioning profiles, notarisation credentials and
offline private keys stay outside source control. The release scripts verify
nested signatures, hardened runtime and identity before notarisation. Successful
notarisation and clean-Mac Gatekeeper acceptance must be recorded separately.

`pnpm release:build` verifies a local app package and writes
`package-inspection.json` and `qwen4-native.cdx.json` beside the `macos/` bundle
directory. The CycloneDX supplement records the signed arm64 Qwen4 worker hash,
archive and protocol pins, and the statically linked libraries with their
bundled licences. Include those entries in the full release SBOM alongside the
other native runtimes and the locked Rust and JavaScript dependencies.
The package inspection also records the Glimmer worker hash, engine pin and
transport version. The source build uses CMake and Ninja for that worker and
checks the sealed app's Glimmer and Inkling catalogue profiles before reporting
success. The Inkling smoke check verifies its required download modules and
worker protocol without loading model files.

### Glimmer 1.5 release notes

Signed Apple Silicon builds offer the official Muse Glimmer 1.5 30B INT4
profile for text, reasoning, images and structured tools. Real-weight
qualification ran in signed Staging on an M1 Pro with 32 GiB, including
automatic activation of the installed DFlash-2 draft. The local release
package passed worker launch and catalogue checks. Glimmer reuses
eligible prefixes in the same chat. The target and projector are downloaded
or imported separately from the app. Glimmer 1.0 is retired and chat history
remains readable. See [model setup and limits](usage.md).

The repository contains the public Minisign verification key. Choosing
**Check for updates** uses the manual
`https://minutus.ai/releases/latest.json` feed. The signature covers the installer
and its signed version. The app saves only a verified installer, preserving
quarantine; the user quits Minutus and installs through Finder. Unsigned artefacts
are rejected. The enrolled public key is in `src-tauri/release-updater.pub`;
empty or invalid keys disable update networking. Offer beta DMGs as manual
downloads from the release page. Reserve the updater feed for newer stable
versions.

Maintainer commands, after preparing the ignored signing configuration and the
reviewed runtime payload:

```sh
python3 scripts/macos_distribution.py check
export MINUTUS_RELEASE_SKILL_PYTHON="$HOME/.minutus/skill-python/bin/python"
export MINUTUS_RELEASE_SKILL_POPPLER_BIN=/opt/homebrew/Cellar/poppler/25.04.0/bin
pnpm release:sign
pnpm release:verify
pnpm release:notarize
```

Official signing builds and seals the Python worker before compiling the app,
then verifies that the final bundle includes the worker with the identity the
app expects. The release worker uses the signed native toolchain fingerprints
and locates the skill environment in the current user's home directory. Set up
the qualification environment as described in [Python skill setup](skills-python.md).

Notarisation writes the DMG and reports beneath
`target/aarch64-apple-darwin/release/bundle/distribution/`. The release tool mounts
the image read-only before DMG submission, checks the installer layout and
verifies that the enclosed app matches the inspected application byte-for-byte.
Distribution metadata and offline update signing have their own release steps.

## Update feed contract

`latest.json` contains exactly three fields: `version`, `url` and `signature`.
Keep release notes, SHA-256, source commit and SBOM in separate release metadata;
extra fields in the updater feed are rejected. `signature` is the complete
Minisign signature text or its base64 encoding. Its authenticated trusted comment
must contain exactly one tab-delimited `version:VERSION` field matching the feed.

The DMG URL must use HTTPS on `minutus.ai`, under `/releases/`, with no query or
fragment. Downloads are capped at 512 MiB. See the
[enforced policy](../src-tauri/src/updates/policy.rs) before preparing a feed.

## Remaining DMG launch gates

- Complete Developer ID signing, accepted notarisation and final DMG qualification.
- Publish the offline-signed artefacts/feed and qualify the complete update installation.
- Publish the release SBOM and pass `python3 scripts/check_dependency_policy.py`.
  The temporary paste exception requires review by 2027-10-13.

Public CI validates source builds and tests. It does not hold production signing
credentials, notarise releases automatically, or enrol an updater trust key.
It separately executes both signed XPC qualification scripts and the Rust and
JavaScript dependency gates. Ordinary Cargo tests explicitly mark packaged XPC
fixtures ignored; they are not evidence of completed containment qualification.

The packaged Solidity compiler uses macOS JavaScriptCore in its own contained
helper. Its two host-pinned copies carry only the reviewed hardened-runtime JIT
entitlement. Distribution verification attests the compiler and its XPC service
against the host's embedded identities before accepting that exception; JIT in
other executable code, debugging, unsigned executable memory and disabled library
validation remain rejected.
