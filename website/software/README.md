# Website Software Downloads

This directory is intentional and must not be treated as cleanup junk.

DIT Pro is deployed through Vercel, which is reachable from mainland China. GitHub Releases can be unreliable or inaccessible for users in mainland China, so the website keeps installer backups in this directory and uses them as same-origin fallback downloads.

Download routing:

- The official download prefers GitHub Release assets, with a website-hosted installer for mainland China and when GitHub cannot be reached. A separate backup link always uses the website.
- `latest.json` lists the latest official release and includes GitHub and website-hosted installers for macOS, Windows, and Debian/Ubuntu x64. All current desktop builds check this manifest or the official version in the homepage metadata.
- `latest-beta.json` is a compatibility endpoint for previously installed prerelease builds. It mirrors the official release so those builds also discover the latest official version. Publish both files with matching versions. Keep RC distribution in internal testing.

Cleanup rule:

- Do not delete `*.dmg`, `*.exe`, `*.deb`, or `latest*.json` from this directory during local repository cleanup.
- Only replace or remove these files as part of a deliberate release/distribution update.
