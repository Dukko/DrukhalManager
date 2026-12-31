<div align="center">

<img src="data/icons/io.github.dukko.DrukhalManager.svg" width="112" alt="">

# DrukhalManager

A Stellaris mod manager for Linux and Windows that can merge conflicting mods with AI.

[![Latest release](https://img.shields.io/github/v/release/Dukko/DrukhalManager?label=release&color=4a86cf)](https://github.com/Dukko/DrukhalManager/releases/latest)
[![CI](https://github.com/Dukko/DrukhalManager/actions/workflows/ci.yml/badge.svg)](https://github.com/Dukko/DrukhalManager/actions/workflows/ci.yml)
[![Flatpak](https://img.shields.io/badge/install-Flatpak-4a90d9?logo=flatpak&logoColor=white)](#flatpak-any-distro)
[![Windows](https://img.shields.io/badge/download-Windows-0078d4)](#windows)
[![License: MIT](https://img.shields.io/badge/license-MIT-green)](LICENSE)

<img src="docs/screenshots/hero.png" alt="The load order" width="860">

</div>

I play Stellaris on Linux with around 150 mods, and two things kept messing up my evenings: working out which mods overwrite each other, and fixing the load order after every Steam update. [Irony Mod Manager](https://github.com/bcssov/IronyModManager) solves the first one well, but I wanted something native to my desktop that could also do the annoying and boring parts of merging for me. DrukhalManager is an opinionated fork of Irony, rewritten in Rust with an interface built in [iced](https://iced.rs). It started on Linux and now runs on Windows too. Version 3.0 replaced the earlier GTK interface with iced.

It does the usual mod manager things (load orders, collections, Paradox Launcher playsets) and a few **less usual** ones:

* Shows every file and object that more than one mod changes, with each mod's version beside an editable merge draft, and tells you which version the game ends up using and why. Which folders keep the first definition and which the last follows Irony Mod Manager's Stellaris rules.
* Merges two conflicting versions with Claude or any OpenAI-compatible model, using the base game's version as a reference, and saves the result to a patch mod that loads last. Your mods are never touched.
* Merges the easy ones without AI: if only one mod actually changed something, let's not burn computing power for no reason.
* Checks your mods' scripts against the game's own documentation and finds effects and triggers the current game no longer has, which it otherwise skips without a word. Fix with AI rewrites them for you to review.
* Shows which objects a game update changed that your mods still replace with their own copy, and brings them up to date with AI (**Update All**) or by hand.
* Reads the game's `script_profiler` output and credits each mod with its share of the script time.
* Sorts your load order the way the community guides suggest, with sub-mods under the mod they belong to.
* Remembers which mods each campaign was played with, and can freeze a collection so a Workshop update doesn't break a game in progress (like Irony's collection merge, but faster).
* Takes its colours from your desktop: matugen, DankMaterialShell, Gradience or Omarchy palettes, following a theme switch as it happens.

### Should you use it?

Probably not if you play anything other than Stellaris; Irony supports several Paradox games and has years more testing behind it. AI merging also isn't free or magic. Each merge is an API call you pay for (or a local model you run), and you should read what comes back before saving it. DrukhalManager shows you a cost estimate and the full result, but you still need to know what's going on and not mash accept.

## Installing

### Flatpak (any distro)

```sh
flatpak install --user https://dukko.github.io/DrukhalManager/io.github.dukko.DrukhalManager.flatpakref
```

Updates arrive with `flatpak update` or your software centre. DrukhalManager also tells you when a new version is out and can install it for you from its **Updates** page. The GNOME runtime comes from Flathub, and the repository is signed with [`flatpak/drukhal-manager.gpg`](flatpak/drukhal-manager.gpg).

<details>
<summary>Offline installs, self-updates, and Steam on another drive</summary>

<br>

**Offline:** download `DrukhalManager.flatpak` from the [latest release](https://github.com/Dukko/DrukhalManager/releases/latest) and run `flatpak install --user DrukhalManager.flatpak`. It updates from the same repository.

**Updating from inside the app:** the first time, Flatpak asks whether DrukhalManager may update itself. Desktops without a portal for that question, such as niri or sway, can't show it, so allow it yourself:

```sh
flatpak permission-set flatpak updates io.github.dukko.DrukhalManager yes
```

**Steam elsewhere:** the sandbox can see your home folder. If Steam or a Steam library lives somewhere else, such as another drive, DrukhalManager shows the command that grants access:

```sh
flatpak override --user --filesystem=/path/to/Steam io.github.dukko.DrukhalManager
```

In the Flatpak, **Launch** starts the game through Steam.

</details>

### Windows

Download `DrukhalManager-setup-x64.exe` from the [latest release](https://github.com/Dukko/DrukhalManager/releases/latest) and run it. It installs for your user only (no administrator rights needed) and adds DrukhalManager to the Start menu. The app tells you when a new version is out; run the new installer to update. Uninstall it from **Settings → Apps**.

Prefer not to install anything? Download `DrukhalManager-windows-x64.zip` instead, unzip it anywhere, and run `DrukhalManager\bin\DrukhalManager.exe`. To update, replace the folder with the new one.

Either way, settings go in `%APPDATA%\DrukhalManager`, and backups, logs and caches in `%LOCALAPPDATA%\DrukhalManager`. Uninstalling leaves them there.

The downloads aren't code-signed yet, so the first time you run one Windows SmartScreen says "Windows protected your PC". Click **More info → Run anyway**.

The Windows version uses the same interface as on Linux. If something behaves differently from Linux, please [open an issue](https://github.com/Dukko/DrukhalManager/issues).

### Arch or CachyOS

```sh
cd packaging/arch
makepkg -si
```

This builds `drukhal-manager-git` from the latest source on `master` and installs it with a desktop entry and icon.

## Load order

Drag mods around, move one from its row menu, or press **Smart Sort**. Ctrl+click or Shift+click to select several mods, then enable, disable, move or categorise them all at once; **Select All Shown** selects everything the current view or search shows. Undo and Redo (Ctrl+Z, Ctrl+Shift+Z) cover changes to the order. Rows show each mod's checks, such as not updated for your game version or loading before something it needs, and **Mods not updated for this game…** can disable the outdated ones for now, after keeping your full load order as a collection.

Smart Sort follows the order the community guides use: unofficial patches (`~`) first, then graphics, flavor, shipsets, galaxy generation, gameplay, large overhauls, compatibility patches, UI mods, UI patches, and universal patches (`!`) last. It decides where a mod goes from its name, its dependencies and the folders it ships, because Workshop tags are often wrong. You get a preview before anything moves, and can move a mod to another section there before applying.

The search box takes filters as well as names. `enabled:yes conflicts:yes` lists the enabled mods with conflicts, `source:local || giga` finds local mods or anything called giga, and `--` leaves things out. The sidebar also offers ready-made views, such as the mods that need attention.

Also on this page:

* **Collections** are named load orders, each synced to its own Paradox Launcher playset. You can import a playset, a Workshop collection link, or a load order a friend pasted, and share one as a file or text, with your notes if you like.
* **Unused mods** (in Housekeeping) lists mods that change nothing in game. When two mods ship the same file the game uses the one that loads last, so a mod whose files are all replaced by mods below it does nothing; the list shows which mods replace it and lets you turn it off, and skips mods that another mod needs. **Check the load order** finds a mod loaded above a big mod that replaces most of its files and can move it directly below.
* **Notes** on a mod, for things like "keep this below UIOD or the outliner breaks". Search finds them.
* **Freeze This Collection…** copies its Workshop mods into local ones, so you can finish a campaign on the versions you started with.
* **Extra Mod Folder** (Preferences) loads mods kept elsewhere, such as on another drive, and a collection's merged patch can be moved there too.
* **Find Compatibility Patches…** searches the Workshop for patches between mods you run that you haven't subscribed to. It's on the Compatibility Patches header in the list, or in the sidebar while you have none. It needs a Steam Web API key (**Preferences → Steam**).
* **Descriptor repair** fixes `.mod` files pointing at folders that no longer exist, after backing them up.

## Conflicts

<img src="docs/screenshots/conflicts-framed.png" alt="The Conflicts page, with a list of conflicts and two versions of one object side by side">

Pick a conflict on the left and you get each mod's version next to an editable merge draft, with the differences highlighted. The one the game actually loads is marked **In game**, with the reason it wins (it loads last, or the folder keeps the first definition the game reads). Which folders keep the first definition follows [Irony Mod Manager's Stellaris rules](https://github.com/bcssov/IronyModManager), checked against the Stellaris wiki and 4.6. Conflicts labelled **Simple** are the easy kind, where only one mod changed anything or every mod ships the same thing, and **Merge simple ones** settles them without AI. Finished conflicts fold into a Done section at the bottom of the list.

The draft is editable, so you can fix things by hand. **Take Change** copies a single difference across, **Changed Lines Only** hides the parts that match, and **Base Game** compares against the vanilla file instead. If you'd rather use Meld or KDiff3, **Merge Tool…** opens both versions there.

Most of the noise in a big mod list is graphics and localisation files I usually don't care about. You can ignore one conflict, a folder, or a pattern like `gfx/**`, and the rule editor tells you how many conflicts each rule hides.

| Shortcut | Does |
| --- | --- |
| Alt+Page Down / Alt+Page Up | Next / previous conflict |
| Alt+Left / Alt+Right | Use the left / right version |
| Alt+M | Merge with AI |
| Alt+I | Ignore the conflict |

Ctrl+K opens the command palette, which reaches most of the app by name; **Keyboard Shortcuts** in Preferences lists the rest.

## Merging with AI

**Merge with AI** sends both versions, and the base game's when there is one, to the model you've picked in Preferences. With three or more mods it works through them one at a time, merging the result with the next mod's version until you're left with one to review. **Merge All with AI** does a whole folder and tells you roughly how many calls and how much money that'll be before it starts. Results stream in as the model writes them, you can stop a merge, and the draft stays editable.

The model only ever sees the conflicting definitions, not your whole mod folder. When it returns something with broken syntax, it gets one more try with the error message before the merge counts as failed.

Results go into a merged patch mod, one per collection, that loads last. If one of the mods or the game updates later, the merges that depended on it are flagged as outdated. Where you picked one mod's version and only that mod changed, one click takes its new version. The patch is backed up before every Merge All, and the backups can be restored from Housekeeping.

<table>
<tr>
<td width="50%"><img src="docs/screenshots/preferences-ai.png" alt="AI Merging preferences: choose Claude or an OpenAI-compatible endpoint such as OpenRouter"></td>
<td width="50%"><img src="docs/screenshots/ignore-rules.png" alt="The Ignore Rules editor"></td>
</tr>
<tr>
<td>Claude, OpenRouter, or a local server like Ollama or LM Studio.</td>
<td>Ignore rules, with a count of what each one hides.</td>
</tr>
</table>

API keys go in your system keyring. Without a keyring they're stored in a settings file only your user can read.

**Model Instructions** in the same page is added to every AI request. The default asks the model to work from the text it was given and keep its reasoning short, which avoids long deliberations about things that aren't in the object; edit it, or reset it with one click.

## Launching

**Launch Stellaris** starts the game with your load order, and **Continue last save** loads your last save straight away. Around it:

* **Updates** lists the mods Steam updated since you last launched from here, and the Workshop updates Steam hasn't downloaded yet, with links to their change notes. It's also where DrukhalManager says a new release is out.
* **Saves** lists the campaigns you started from DrukhalManager, the mods each one was played with, and the game's own save files, and warns before you continue one with a different load order.
* **Multiplayer Check** (in Collections) saves a report of your game and mod files for multiplayer desyncs. Swap reports with the other players and open theirs, and it lists the files that differ.
* **DLC** (in Housekeeping) turns DLC on or off for your next game.
* **Find the crashing mod** (from the Logs page or the command palette) turns off half your mods, has you launch the game, and keeps halving until it finds the one that crashes. Your load order is put back afterwards.

## When something goes wrong

If the last game logged errors, the **Logs** page shows them credited to the mods they came from, real problems first and known-harmless ones explained below. A fixable error can be corrected with **Fix with AI** or **Edit by Hand**, and either result goes into the merged patch. **Script Check** finds effects and triggers the current game no longer has, and **Update All with AI** brings objects a game update changed up to date. The bell in the header keeps every notification, so you can go back to one you missed. If you hit a bug, **Preferences → About → Copy Diagnostics** copies a short report you can paste into an issue; it never includes API keys, prompts or file contents.

There's a longer how-to for each of these in the [wiki](https://github.com/Dukko/DrukhalManager/wiki).

## Building

Requires Rust, a C compiler and gettext, to compile the translations (Fedora `gcc pkg-config gettext gettext-devel`, Arch `gcc pkgconf gettext`, MSYS2 `mingw-w64-ucrt-x86_64-gettext`). The interface, in iced, loads the windowing and graphics libraries when it starts, so there are no other development files to install; at run time it needs Wayland or X11 and a Vulkan driver (software rendering is the fallback without a GPU).

The code is a Cargo workspace: `core/` (`drukhal-core`) is everything without a UI (mods, load orders, the game, conflict scans, merging, settings), and `src/` is the interface built on it. CI checks the core never pulls in a UI toolkit.

```sh
cargo run --release
```

To try it without the game, `tools/demo-library.py` makes a pretend Stellaris setup (mods, a load order and a stand-in game) and prints how to run the app against it.

To install by hand elsewhere, copy `target/release/drukhal-manager` to your `PATH`, `data/io.github.dukko.DrukhalManager.desktop` to `share/applications`, `target/i18n/locale` to `share/locale`, and the icon from `data/icons` to `share/icons/hicolor/scalable/apps`.

On Windows, build in an [MSYS2](https://www.msys2.org/) UCRT64 shell with the packages listed in `.github/workflows/windows-bundle.yml`. `packaging/windows/bundle.sh` builds a release and gathers it with the DLLs it needs into a folder that runs without MSYS2.

## Translating

The app's own strings are translated with gettext; the sources stay in English and the translations live in `po/`. To add a language:

```sh
msginit --input po/drukhal-manager.pot --locale=de_DE.UTF-8 --output-file=po/de.po
# translate po/de.po with Poedit, Lokalize, or Weblate
LANG=de_DE.UTF-8 cargo run
```

`po/README.md` explains the placeholders and how to try a translation without installing it. Run `po/check-placeholders.sh` before sending a translation, or `po/check-pot.sh` after changing UI strings; CI runs both. Translations are also collected on [Weblate](https://hosted.weblate.org/projects/drukhalmanager/drukhalmanager/); each `.po` file is compiled into the Flatpak, the Windows bundle and the Arch package.

<details>
<summary>Releasing</summary>

<br>

1. Bump the version in `Cargo.toml` and add a `<release>` to `data/io.github.dukko.DrukhalManager.metainfo.xml`.
2. If the release adds a permission to `flatpak/io.github.dukko.DrukhalManager.yml`, say so in the release notes: Flatpak won't let the app update itself into it, so users update with `flatpak update` or their software centre instead.
3. If dependencies changed, regenerate `flatpak/cargo-sources.json` (see `flatpak/generate-cargo-sources.py`); the build fails if it is stale.
4. If UI strings changed, run `po/update-pot.sh` and commit the template; CI fails when it is out of date.
5. Merge it into `master` through a pull request. The *Tag release* workflow tags `vX.Y.Z`, builds the Flatpak, publishes the signed repository to GitHub Pages and attaches `DrukhalManager.flatpak` to the release. The *Windows bundle* workflow attaches the installer `DrukhalManager-setup-x64.exe` and `DrukhalManager-windows-x64.zip` once the release exists. For a stable version it then opens the PR that adds the version to winget, using the `WINGET_TOKEN` secret (a classic token with `public_repo` scope; replace it when it expires). It skips until the package's first PR has been accepted.

</details>

## Credits

DrukhalManager is a fork of [Irony Mod Manager](https://github.com/bcssov/IronyModManager) by Mario (bcssov), and wouldn't exist without it. Irony already ships a native Linux build with Proton support; DrukhalManager is a Rust alternative focused on AI-assisted merging and QoL features I personally wanted. Irony's design and behaviour are the reference for this rewrite: its conflict solver, override rules, collections, load order checks and descriptor handling are the models for DrukhalManager's, and code ported from it is marked at the top of the relevant source files. Thank you, Mario.

Several algorithms and features (field-level 3-way/2-way Smart Merge, override script-impact analysis, Steam Workshop metadata signals, disabled-mod risk scoring and What-If simulation, fuzzy dependency matching and minimal-movement sorting, transitive `@var` resolution, silent vanilla-wins FIOS detection, collection diffing, collapsible section separators, permanent `.orig` backups, process guard, Encyclopedia catalog, and Tech Tree Whiteboard) are adapted from [Codex: Stellaris](https://github.com/ozzifan/codex-stellaris) by ozzifan (MIT License, copyright 2026 Stellaris Codex Contributors). Thank you, ozzifan.

### Built with AI assistance

Most of DrukhalManager's code was written by Claude (Anthropic's AI model) working as a coding assistant: I chose what to build, reviewed it, and tested it with my own mods. Commits written with it are marked `Co-Authored-By: Claude`. AI merging is a separate feature that uses whichever provider you pick in Preferences.

## Privacy

DrukhalManager includes no telemetry or developer backend. See [PRIVACY.md](PRIVACY.md) for details on third-party AI/Workshop/GitHub requests, credential handling, local data retention and deletion, and user controls.

## License

MIT, like Irony Mod Manager. See [LICENSE](LICENSE) and [NOTICE](NOTICE).
