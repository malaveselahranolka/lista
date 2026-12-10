# Lišta

Lišta ukazuje přímo v hlavním panelu Windows 11, kolik máš vyčerpáno z limitů Claude Code, Codexu a Antigravity a co tví agenti právě dělají. Žádosti Claude Code o svolení můžeš schvalovat jedním klikem, aniž přepínáš okna.

[English below](#english)

## Co umí

- **Limity** všech tří služeb (5 hodin a týden) s časem do obnovení. Obnovují se samy: Codex a Antigravity každou minutu, Claude každé 2 minuty, protože častější dotazy jeho služba odmítá.
- **Dva vzhledy**, vybereš při prvním spuštění:
  - **Limity:** měřáky přímo na liště.
  - **Pilulka:** kapsle s tím, co agent právě dělá, rozbalí se do karty s detaily.
- **Pop-up** s běžícími relacemi. Kliknutím na relaci přepneš rovnou do jejího chatu.
- **Přehled**, samostatné okno se sekcemi:
  - agenti
  - živý průběh
  - ke schválení
  - chyby
  - projekty
  - upozornění
  - limity
- **Upozornění**, když se blížíš k limitu.
- **Schvalování žádostí Claude Code** z Lišty (volitelné, zapojuješ ručně, viz [SCHVALOVANI.md](SCHVALOVANI.md)).
- **Ctrl+Alt+L** otevře a zavře pop-up.

## Instalace

V PowerShellu:

```powershell
irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/install.ps1 | iex
```

- Stáhne poslední verzi a ověří její kontrolní součet.
- Nainstaluje ji do `%LOCALAPPDATA%\Programs\Lista`, přidá do nabídky Start a spustí. Práva správce nepotřebuje.
- Lišta se pak spouští s Windows. Vypneš to v jejím menu (pravý klik → Spouštět s Windows).

**Ručně:**
1. Stáhni `Lista-x64.zip` z [Releases](https://github.com/malaveselahranolka/lista/releases/latest).
2. Rozbal ho a spusť `lista.exe`.

Soubory nejsou digitálně podepsané, takže Windows SmartScreen se může zeptat. Pak klikni na „Další informace → Přesto spustit“.

**Odinstalace:**

```powershell
irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/uninstall.ps1 | iex
```

Nastavení zůstane v `%APPDATA%\Lista`. Smaž tu složku, pokud ho nechceš.

**Požadavky:** Windows 11 (x64) a nainstalované, přihlášené nástroje, které chceš sledovat.

## Co Lišta čte a mění

Přečti si to, než ji spustíš.

- **Přihlášení nástrojů (jen čte):**
  - Claude Code: `%USERPROFILE%\.claude\.credentials.json`
  - Codex: `%USERPROFILE%\.codex\auth.json`
  - Antigravity: Lišta spouští jeho vlastní příkaz `agy usage`.
- **Využití zjišťuje každou minutu nebo dvě** na neoficiálních adresách služeb:
  - `api.anthropic.com/api/oauth/usage`
  - `chatgpt.com/backend-api/wham/usage`

  Ty se můžou kdykoli změnit nebo přestat fungovat.
- **Přihlášení Claude Code obnovuje a zapisuje zpět.**
  - Přístupový token Claude Code platí jen pár hodin a aplikace Claude ho obnovuje, až když zase pracuje.
  - Když token vyprší, Lišta ho obnoví stejně jako Claude Code, pod jeho vlastním zámkem. Nové tokeny zapíše zpět do `.credentials.json`.
  - Podmínky Anthropicu omezují použití přihlášení z předplatného Claude (Pro, Max) mimo jeho vlastní aplikace. Lištu používáš na vlastní riziko.
- **Místní historie relací (jen čte):** `~/.claude/projects`, databáze Codexu a Antigravity. Z ní skládá přehled relací, chyb a tokenů.
- **Nic jiného nikam neposílá.** Lišta nemá telemetrii a s autory služeb nesouvisí.
- **Nastavení a poslední známé limity** ukládá do `%APPDATA%\Lista`.

## Sestavení ze zdrojů

Potřebuješ Rust 1.85 nebo novější s toolchainem MSVC:

```powershell
cargo build --release --locked --bin lista --bin lista-hook
```

## Licence

MIT, viz [LICENSE](LICENSE).
- Vkládání do hlavního panelu a přístup k limitům vychází z projektu [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor) (MIT), viz [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
- Claude, Codex a Antigravity jsou ochranné známky svých vlastníků. Lišta s nimi nijak nesouvisí a jejich ikony používá jen k označení služby.

---

## English

Lišta ("taskbar" in Czech) shows your Claude Code, Codex and Antigravity usage limits right in the Windows 11 taskbar, together with what your coding agents are doing. You can also approve Claude Code's permission requests with one click without switching windows. The interface is in Czech.

### Features

- **Limits** for all three services (5-hour and weekly), with time to reset. They refresh on their own: Codex and Antigravity every minute, Claude every 2 minutes, because its service turns down more frequent requests.
- **Two looks**, picked on first run:
  - **Limity:** meters in the taskbar.
  - **Pilulka:** a capsule with the agent's current step that expands into a card.
- **Pop-up** with running sessions. Click a session to jump to its chat.
- **Přehled**, an overview window with sections for:
  - agents
  - live trace
  - approvals
  - errors
  - projects
  - notifications
  - limits
- **Alerts** when you get close to a limit.
- **Approve Claude Code permission requests** from the taskbar (optional, wired up by hand: see [SCHVALOVANI.md](SCHVALOVANI.md), in Czech).
- **Ctrl+Alt+L** opens and closes the pop-up.

### Install

In PowerShell:

```powershell
irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/install.ps1 | iex
```

- Downloads the latest release and checks its SHA-256.
- Installs it to `%LOCALAPPDATA%\Programs\Lista`, adds it to the Start menu and starts it. No admin rights needed.
- Lišta then starts with Windows. Turn that off in its menu (right-click → Spouštět s Windows).

**Manual:**
1. Download `Lista-x64.zip` from [Releases](https://github.com/malaveselahranolka/lista/releases/latest).
2. Unzip it and run `lista.exe`.

The binaries are not code-signed, so SmartScreen may ask. Click "More info → Run anyway".

**Uninstall:**

```powershell
irm https://raw.githubusercontent.com/malaveselahranolka/lista/main/uninstall.ps1 | iex
```

Settings stay in `%APPDATA%\Lista`. Delete that folder if you don't want them.

**Requirements:** Windows 11 (x64), and the tools you want to watch installed and signed in.

### What Lišta reads and changes

Read this before you run it.

- **Tool sign-ins (read only):**
  - Claude Code: `%USERPROFILE%\.claude\.credentials.json`
  - Codex: `%USERPROFILE%\.codex\auth.json`
  - Antigravity: Lišta runs its own `agy usage` command.
- **Usage, checked every minute or two** at the services' unofficial endpoints:
  - `api.anthropic.com/api/oauth/usage`
  - `chatgpt.com/backend-api/wham/usage`

  These can change or stop working at any time.
- **Renews Claude Code's sign-in and writes it back.**
  - Claude Code's access token lasts a few hours, and the Claude app renews it only when it next works.
  - When it expires, Lišta renews it the way Claude Code does, under Claude Code's own lock, and writes the new tokens back to `.credentials.json`.
  - Anthropic's terms restrict using Claude subscription (Pro, Max) sign-ins outside its own apps. Use Lišta at your own risk.
- **Local session history (read only):** `~/.claude/projects` and the Codex and Antigravity databases. These feed the session, error and token views.
- **Nothing else is sent anywhere.** There is no telemetry, and Lišta is not affiliated with any of these services.
- **Settings and the last known limits** are kept in `%APPDATA%\Lista`.

### Build from source

Rust 1.85 or newer with the MSVC toolchain:

```powershell
cargo build --release --locked --bin lista --bin lista-hook
```

### License

MIT, see [LICENSE](LICENSE).
- Taskbar embedding and the usage lookups follow [CodeZeno/Claude-Code-Usage-Monitor](https://github.com/CodeZeno/Claude-Code-Usage-Monitor) (MIT), see [THIRD-PARTY-NOTICES.md](THIRD-PARTY-NOTICES.md).
- Claude, Codex and Antigravity are trademarks of their owners. Lišta is not affiliated with them and uses their icons only to label each service.
