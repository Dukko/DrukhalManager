# DrukhalManager Privacy Policy

**Effective / Last Updated:** 2026-12-31
**Product:** DrukhalManager (v1.0.0 and later — Windows installer/portable, Linux native/Flatpak, and `dmctl`)
**Publisher:** Dukko
**Repository:** <https://github.com/Dukko/DrukhalManager>

## Summary

DrukhalManager includes **no telemetry, analytics, crash-reporting servers, advertising, or user accounts**. Dukko operates no backend server and never collects, stores, or receives your data. All network requests go directly from your device to third-party services you choose to use (or to GitHub for update checks).

## Third-Party Providers, Subprocessors, and Network Services

Depending on the features you use, DrukhalManager communicates directly with the following services:

### 1. Anthropic (Claude API)
- **Endpoints:** `https://api.anthropic.com/v1/messages`, `https://api.anthropic.com/v1/models`
- **When called:** Only when Claude is selected as your AI provider, credentials are configured (in Preferences or via `ANTHROPIC_API_KEY`), and you trigger an AI action or refresh the model list.
- **Privacy policy:** <https://www.anthropic.com/legal/privacy>

### 2. User-Configured OpenAI-Compatible AI Providers
- **Endpoints:** Any base URL you configure in Preferences, such as:
  - **OpenRouter** (`https://openrouter.ai/api/v1`) — <https://openrouter.ai/privacy>
  - **OpenAI** (`https://api.openai.com/v1`) — <https://openai.com/privacy>
  - Other remote `https://` OpenAI-compatible services you enter
  - **Local / self-hosted servers** (e.g., Ollama or LM Studio on `localhost`, `127.0.0.1`, `[::1]`, or Tailscale endpoints such as `*.ts.net`, `100.64.0.0/10`, `fd7a:115c:a1e0::/48`), where content stays on your machine or private network
- **Transport & storage notes:** In releases after v1.0.0, remote AI endpoints must use `https://` (plain `http://` is restricted to loopback and Tailscale addresses). OpenAI Responses API requests send `store: false` when supported by the endpoint.

### 3. Steam / Valve (Steam Web API and CDN)
- **Public unauthenticated requests:** `https://api.steampowered.com/ISteamRemoteStorage/GetCollectionDetails/v1/`, `https://api.steampowered.com/ISteamRemoteStorage/GetPublishedFileDetails/v1/`, and HTTPS preview image fetches from Steam's CDN. These send only numeric Steam Workshop collection/item IDs and `User-Agent: DrukhalManager/<version>` to import collections, download mod preview thumbnails, check Workshop update times, and (in newer releases) check public Workshop metadata such as delisted status.
- **Optional authenticated requests:** `https://api.steampowered.com/IPublishedFileService/GetDetails/v1/` and `https://api.steampowered.com/IPublishedFileService/QueryFiles/v1/`. Called **only** if you enter a Steam Web API key and request Workshop requirements or compatibility-patch discovery. Sends your Steam Web API key and the relevant numeric Workshop mod IDs.
- **Privacy policy:** <https://store.steampowered.com/privacy_agreement/>

### 4. GitHub (Update Checks and Release Downloads)
- **Endpoints:** `https://api.github.com/repos/Dukko/DrukhalManager/releases/latest` (or `/releases?per_page=20` if you opt into prereleases) and `https://github.com/Dukko/DrukhalManager/releases/download/...`
- **When called:** When you manually check for updates or enable startup update checks (off by default on Windows and native Linux; on by default only in Flatpak, where Flatpak handles updates).
- **Data sent:** Standard HTTP headers including `User-Agent: DrukhalManager/<version>`. Downloaded installers/archives are verified against `.sha256` checksums before running.
- **Privacy policy:** <https://docs.github.com/en/site-policy/privacy-policies/github-general-privacy-statement>

### 5. Local OS Handlers and External Merge Tools
- Opening links (`steam://`, Steam Workshop pages, GitHub) delegates to your operating system handler (`explorer` on Windows, `xdg-open` / desktop portal on Linux).
- Configured external merge tools (e.g., Meld, KDiff3, VS Code) run locally on temporary files inside the cache directory.

## Content Transmitted to AI Providers

AI requests are made **only on explicit user action** — such as *Merge with AI*, *Merge All*, *Fix with AI*, *Update with AI* / *Update All*, *Repair with AI*, or refreshing the model list in Preferences.

When you initiate an AI request, DrukhalManager transmits to the selected provider:
- Selected conflicting or target mod script, definition, or file text and relative file paths
- Corresponding base-game (vanilla Stellaris) definition or file text, game version, and game script reference documentation where applicable
- Relevant mod display names, load-order context, and (for error repair) selected Stellaris error-log lines
- DrukhalManager's system prompt and any custom **Model Instructions** you entered in Preferences
- Authentication header (`x-api-key` for Anthropic, `Authorization: Bearer <key>` for OpenAI-compatible providers when a key is set)

DrukhalManager **does not** send unrelated mods, save games, Steam or Paradox account credentials, DrukhalManager diagnostic logs, or unrelated personal files to AI providers.

> **Important:** Do not place personal or sensitive information in custom Model Instructions or local mod files that you send to a remote AI provider. Each third-party provider processes transmitted data under its own privacy policy, terms, and retention rules.

## Credential Handling

DrukhalManager accepts:
- An AI provider API key (Anthropic API key, optional `ANTHROPIC_API_KEY` environment variable fallback, or optional OpenAI-compatible provider key)
- An optional Steam Web API key

How credentials are stored and protected:
- **Primary storage (OS credential store):**
  - **Windows:** Windows Credential Manager (`io.github.dukko.DrukhalManager/<provider>`)
  - **Linux (native):** Secret Service (GNOME Keyring / KWallet via `oo7`)
  - **Linux (Flatpak):** Encrypted XDG Secret portal store
  - In DrukhalManager 4.0+, OpenAI-compatible keys are isolated per normalized origin (`scheme://host[:port]`) so switching endpoints never reuses an existing Bearer token on another host.
- **Fallback storage:** Only when no OS keyring or Credential Manager is available, credentials are written to `settings.json` (with `0600` user-only permissions on Unix; under `%APPDATA%\DrukhalManager` on Windows) and migrated automatically into the OS keyring once available.
- **Log redaction:** Diagnostic logs never record API keys, prompts, or file contents. A redaction filter scrubs URL userinfo credentials, `Authorization` / `x-api-key` headers, query tokens (`key=`, `api_key=`, `access_token=`, `token=`), and common token prefixes (`sk-`, `AIza`, `gsk_`, `ghp_`, `github_pat_`, `xai-`).

## Local Data Retained, Retention, and Deletion

DrukhalManager stores data locally on your device in the following categories:

| Category | Windows Location | Linux Location | Contents & Retention |
| --- | --- | --- | --- |
| **Settings** | `%APPDATA%\DrukhalManager\settings.json` | `~/.config/DrukhalManager/settings.json` (host XDG in Flatpak) | AI provider/model/endpoint URL, Model Instructions, conflict ignore rules and fingerprints, load-order metadata (aliases, notes, custom categories, pinned positions, disabled order), game paths/launch args, update preferences, external merge tool command, and fallback credentials only if no keyring is available. Kept until changed or deleted. Unreadable files are preserved as `settings.json.unreadable-<timestamp>`. |
| **Backups & App Data** | `%LOCALAPPDATA%\DrukhalManager\` | `~/.local/share/DrukhalManager/` | `collections.json`; `backups/` (`launcher-v2.orig.sqlite` + up to 10 rotating launcher DB backups; `dlc_load.orig.json` + up to 20 rotating load-order backups; up to 10 merged-patch snapshots per collection; descriptor repair backups `descriptors-<timestamp>`; removed-mod folders `removed-mod-<timestamp>`); local/private session and save metadata (`saves.json`, `last-session.json`); optional CLI `stash/` and `locks/`. Rotating backups auto-prune to their caps; `.orig` backups, collections, descriptor/removed-mod backups, and session metadata remain until deleted. |
| **Logs** | `%LOCALAPPDATA%\DrukhalManager\logs\` | `~/.local/share/DrukhalManager/logs/` | Rotating diagnostic log (`drukhal-manager.log` plus `.1.log`, `.2.log`, ~1 MB each, ~3 MB max total). Records operational metadata (scans, patch writes/restores, AI provider/model/token-count/timing/outcome, launches, update checks). Never uploaded automatically; shared only if you manually copy a report into a GitHub issue. |
| **Caches** | `%LOCALAPPDATA%\DrukhalManager\cache\` | `~/.cache/DrukhalManager/` (Flatpak sandbox cache for Flatpak) | Rebuildable caches: `conflict-scan.json`, `file-hashes.json`, `archives/`, `merge-tool/`, `previews/`, `workshop-requirements.json`, `workshop-dependents.json`, `workshop-signals.json` (3-day TTL), `base-game/` (pruned to 3 most recent versions), `ai-merges/` (pruned to 250 most recent entries, keyed by SHA-256 input hashes), and `updates/` (older downloads cleaned on startup). Safe to delete at any time. |
| **Merged Outputs & Game Files** | `Documents\Paradox Interactive\Stellaris\mod\` (or configured extra mod dir) | `~/.local/share/Paradox Interactive/Stellaris/mod/` (or configured extra mod dir) | Per-collection merged patch mod folders (e.g., `drukhal_patch_*`) and `.mod` descriptors, optional "Merge into One Mod" outputs, and updates to `dlc_load.json` and `launcher-v2.sqlite` when saving load orders or syncing playsets. Original mods are never modified in place. Kept until removed in DrukhalManager or deleted manually. |

### Uninstallation and Complete Deletion

Uninstalling DrukhalManager removes the program files and shortcuts, while preserving your settings, backups, logs, caches, OS credential store entries, and Stellaris merged patches so upgrades do not lose data. To delete everything:

- **Windows:**
  1. Remove saved entries starting with `io.github.dukko.DrukhalManager/` in **Credential Manager → Windows Credentials**.
  2. Delete `%APPDATA%\DrukhalManager` and `%LOCALAPPDATA%\DrukhalManager`.
  3. Optionally delete `drukhal_patch_*` folders and matching `.mod` files in `Documents\Paradox Interactive\Stellaris\mod\`.
- **Linux:**
  1. Clear keys in Preferences or remove `DrukhalManager` entries in your keyring (GNOME Keyring / KWallet / Seahorse).
  2. Delete `~/.config/DrukhalManager`, `~/.local/share/DrukhalManager`, and `~/.cache/DrukhalManager` (and for Flatpak, `~/.var/app/io.github.dukko.DrukhalManager`).
  3. Optionally delete `drukhal_patch_*` folders and matching `.mod` files in `~/.local/share/Paradox Interactive/Stellaris/mod/`.

## User Controls

- **Opt-in AI merging:** DrukhalManager works offline without any AI provider configured. You see cost estimates before bulk runs and review/edit every AI result before saving it. Configure a local server (Ollama, LM Studio) to keep all mod content on your own device.
- **Credential management:** Clear or replace AI and Steam Web API keys at any time in Preferences (deleting them from both the OS credential store and `settings.json`), or remove them directly from Windows Credential Manager / your Linux keyring.
- **Prompt & scan controls:** Customize or clear **Model Instructions**, configure ignore rules for conflicts/files, and disable or limit localisation scanning.
- **Update checks:** Toggle automatic startup update checks in Preferences (disabled by default on Windows and native Linux).
- **Local data management:** Delete caches, logs, backups, and merged patch folders at any time. Troubleshooting reports stay on your device unless you manually paste them into an issue report.

## Policy Updates and Contact

Changes to this policy are committed to `PRIVACY.md` in the repository with an updated date above. For privacy questions or to report an issue, open a ticket at <https://github.com/Dukko/DrukhalManager/issues>.
