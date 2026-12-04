# Milestone Development Process

[English](MILESTONES.md) | [中文](MILESTONES_CN.md)

This document defines how DIT Pro milestones are planned. The roadmap describes direction; milestones define the scope, acceptance criteria, and release gates for a development cycle.

## Milestone Naming

Use this format:

```text
vX.Y.Z[-prerelease] - Theme
```

Example:

```text
v1.5.0-beta - Cloud Upload Queue and Proxy Delivery
```

Rules:

- Use ASCII hyphen-minus: ` - `.
- Do not use em dash (U+2014) or en dash (U+2013).
- Do not use emoji.
- Describe the deliverable theme, not an internal codename.

## Milestone States

- `Proposed`: suggested but not confirmed.
- `Planned`: scope, priority, and acceptance criteria are confirmed.
- `In Progress`: implementation is active.
- `Code Complete`: implementation is complete and validation has started.
- `Release Candidate`: scope is frozen; only blocking fixes are accepted.
- `Shipped`: released and documented.
- `Deferred`: moved or split into a later milestone.

## Required Milestone Fields

- `Goal`: one sentence describing the problem this cycle solves.
- `Scope`: features and fixes explicitly included in this cycle.
- `Out of scope`: work that should not be pulled into this cycle.
- `Priority`: at least P0/P1/P2.
- `Acceptance tests`: user behaviors and engineering checks that prove completion.
- `Version impact`: expected version type: patch, minor, major, beta, or RC.
- `Distribution impact`: whether DMG/EXE, GitHub Release, or Vercel fallback installers are affected.
- `Docs impact`: whether README, Roadmap, Changelog, Release notes, or Feishu need updates.

## Development Gates

### 1. Planning Gate

Before implementation, confirm:

- Which milestone the work belongs to.
- Whether the change is user-visible.
- Whether a version bump is required.
- Whether installers, website downloads, auto-update metadata, or release notes are affected.

### 2. Implementation Gate

During implementation:

- Do not introduce large refactors unrelated to the milestone.
- Do not split independent tools into separate products unless the milestone explicitly requires it.
- Do not delete installer fallback files in `website/software/`.

### 3. Validation Gate

Before merge or release:

- All P0 acceptance items pass.
- Versions match in `package.json`, `src-tauri/Cargo.toml`, and `src-tauri/tauri.conf.json`.
- If external packages are produced, installers, manifests, and release notes agree.
- GitHub Release copy follows `docs/RELEASE_GUIDE.md`.

### 4. Release Gate

Before publishing:

- Git tag: `vX.Y.Z[-prerelease]`.
- GitHub Release title: `vX.Y.Z[-prerelease] - Short title`.
- No emoji and no em dash.
- Release notes include Summary, Changes, Downloads, Verification, and Known Issues.
- Mainland China download fallback is verified: `website/software/` files match `latest*.json`.

## v2.0.0-beta.1 - NAS offload and desktop workspace

In Progress. P0 covers server-side offload and MHL verification on a Compose host, Linux mounted-volume discovery, and reproducible synthetic offload, failure and recovery tests. P1 covers desktop navigation and queue usability. Base version 2.0.0 with a beta.1 prerelease suffix. Local validation and test packages only. The stable release requires a separate decision after the feature set is agreed. Cloud delivery remains a separate milestone.

## v2.0.0-beta.2 - NAS transfer progress and checkpoint recovery

P0 adds per-file and total copy progress, measured transfer speed and copy ETA, and restart recovery in the same NAS job and archive. Acceptance uses a synthetic card, a container restart during active copying, independent checks for content and retained files, and two consecutive optimized stress runs. Local NAS beta images only. Base version 2.0.0; prerelease suffix beta.2.

The local `2.0.0-beta.2-glass` Docker variant applies the approved desktop component styles to the NAS console and uses the beta.2 engine and data format. Validate static assets and checkpoint recovery in both architectures.

## v2.0.0-beta.3 - NAS multi-destination workspace

The local Docker prerelease adds Tasks, Mounted Storage, and Workflow Presets, plus source and destination folder browsing with both pointer and keyboard operation. Every destination has its own checkpoint, verification result, and ASC MHL. The application base version stays at 2.0.0.

## v2.0.0-beta.4 - Shared desktop UI on macOS, Windows and Docker

Local beta. macOS, Windows and Docker use the same React application and Vite assets. The Docker browser uses an access token and the NAS API to select mounted directories, run real multi-destination offloads and access presets, MHL, reports and rushes logs.

- Verified the shared frontend assets byte-for-byte. The Chromium suite passed 68 checks, and the NAS worker passed 10 checks.
- ARM64 and x86-64 Docker containers resumed the same jobs and archives after a hard stop at 49% of each synthetic card. The completed files retained their inode, modification time and SHA-256. The copied cards passed SHA-256 and MHL verification. The x86-64 container ran under emulation.
- On December 4, 2026, all 17 checks passed in a fresh optimized-build stress run on macOS ARM64. The run covered multi-destination and cascaded copies, concurrent jobs, large files, interruption and recovery, and throughput benchmarks.
- The macOS universal DMG and Windows x64 NSIS package passed archive and embedded asset checks. Native installation and launch, and deployment on physical TerraMaster hardware, remain pending.

Base version 2.0.0 with a beta.4 prerelease suffix. See the [test guide](TESTING_CN.md) for reproduction commands.

## v2.0.0 - Official release distribution

Base version 2.0.0 without a prerelease suffix. The website and desktop app point to the latest official release. Release checks cover macOS and Windows installers, matching GitHub and website installer hashes, same-origin fallback downloads, compatibility with older updaters, and NAS containers on both architectures.

## Current Development Direction

The current milestone should organize these P0 areas:

- Stabilize in-app MHL verification.
- Cloud upload queue and slow-network storage workflow.
- Proxy-only review delivery.
- Integrity verification for Baidu Netdisk, Google Drive, and WebDAV/AList.

Use `docs/ROADMAP.md` and the active GitHub milestone for the exact scope.
