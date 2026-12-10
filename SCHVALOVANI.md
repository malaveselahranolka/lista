# Schvalování z Lišty

Když Claude Code chce něco spustit nebo upravit a čeká na tvoje svolení, Lišta ukáže upozornění nad lištou s tlačítky **Povolit**, **Zamítnout** a **Přepnout**. Stejnou žádost najdeš v pop-upu u dané relace (✕ / ✓) a v Přehledu → Ke schválení, kde je vždycky vidět celý příkaz.

Funguje jen pro Claude Code. Codex a Antigravity podobné napojení nemají.

## Zapojení (jednou, ručně)

Otevři `%USERPROFILE%\.claude\settings.json` a do objektu `"hooks"` přidej klíč `"PermissionRequest"`. Pokud `"hooks"` ještě nemáš, přidej ho celý:

```json
"hooks": {
  "PermissionRequest": [
    {
      "matcher": "",
      "hooks": [
        {
          "type": "command",
          "command": "C:/Users/JMENO/AppData/Local/Programs/Lista/lista-hook.exe --wait 120",
          "timeout": 130
        }
      ]
    }
  ]
}
```

`JMENO` nahraď svým uživatelským jménem ve Windows. Instalátor ti přesný řádek s cestou vypíše na konci.

Když už v `"hooks"` jiné události máš, přidej jen blok `"PermissionRequest": [...]` vedle nich (oddělený čárkou). Projeví se v nově spuštěných relacích Claude Code.

## Jak se chová

- **Povolit / Zamítnout**: odpověď jde rovnou agentovi. Zamítnutí mu řekne „Uživatel to zamítl v Liště.“
- **Přepnout**: Lišta žádost vrátí agentovi a otevře jeho okno. Zeptá se pak sám, jako obvykle.
- **✕ v upozornění** ho jen schová; žádost dál čeká v Přehledu → Ke schválení (a v pop-upu, pokud tam je její relace).
- **✕ v kapsli** (vzhled Pilulka) žádost **zamítne**, stejně jako Zamítnout.
- **Povolit** jde jen tam, kde vidíš celý příkaz. Když se do upozornění nebo řádku nevejde (dlouhý příkaz, víc řádků), tlačítko se změní na **Celý příkaz** a otevře Přehled → Ke schválení. Víc řádků příkazu je naznačeno znakem ⏎. Neviditelné znaky (samotné CR, oddělovače řádků, znaky měnící směr textu, nulové mezery) se ukážou jako značka, třeba ␍ nebo ⟨U+202E⟩, ať vidíš všechno, co se spustí. Příkaz delší než 2000 znaků se v Liště povolit nedá vůbec, jen zamítnout nebo přepnout.
- Kliknutí v prvních 0,7 s po objevení žádosti se nepočítá, ať omylem nepotvrdíš něco, co ti vyskočilo pod kurzor. Platí to na každém místě zvlášť (kapsle, karta, pop-up, Přehled) a znovu pokaždé, když se žádost ukáže. Klik se počítá jen pro žádost, která byla pod kurzorem už při stisku a byla celá vidět (ne napůl odscrollovaná).
- Přehled je samostatné okno. Klik, který ho jen přenese dopředu, nic nestiskne. Žádosti se v něm počítají jako ukázané, jen když je vepředu.
- Do Lišty jdou jen žádosti typu ano/ne (příkazy, úpravy a čtení souborů, web, hledání, MCP nástroje). Schválení plánu a otázky agenta zůstávají v okně Claude Code.
- Když Lišta neběží, když do 2 minut nic nevybereš, nebo když se cokoli pokazí, hook nic nerozhodne a Claude Code se zeptá jako obvykle. Sám od sebe nikdy nic nepovolí.
- Žádost přijme jen Lišta spuštěná pod tvým účtem. Roura má v názvu tvoje SID, pustí jen tvůj účet (a ne procesy s nižší úrovní integrity) a hook si ověří, že rouru vlastní tvůj účet a že na druhé straně běží proces tvého účtu.
- „Povoleno“ ukáže Lišta až ve chvíli, kdy odpověď hook opravdu převzal.
- Vypnutí bez úpravy souboru: v Přehledu → Upozornění vypni „Schválení“. Hook pak hned vrátí žádost Claude Code.

## Neověřeno

- Jestli Claude Code během čekání na hook ukazuje i svůj vlastní dotaz. Dokumentace to pro běžné okno neříká. Když ano, můžeš odpovědět kdekoli. Když ne, dotaz v Claude Code se objeví až po „Přepnout“, po 2 minutách, nebo když Lišta neběží.
- Jestli záložka Code v aplikaci Claude čte hooky z `~/.claude/settings.json` stejně jako terminál.

## Zkouška bez agenta

```powershell
'{"hook_event_name":"PermissionRequest","session_id":"test","cwd":"C:/test","tool_name":"Bash","tool_input":{"command":"echo ahoj"}}' | & "$env:LOCALAPPDATA\Programs\Lista\lista-hook.exe" --wait 30 --debug
```

Ukáže se upozornění. Po kliknutí vypíše hook odpověď. Nic se nespustí, je to jen zkouška.
