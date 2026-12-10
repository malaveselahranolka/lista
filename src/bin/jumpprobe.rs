//! Lists what a click on each current session would open, without opening anything.
fn main() {
    for s in lista::sessions::all() {
        let kind = match s.open {
            lista::sessions::Open::ClaudeApp(_) => "aplikace Claude",
            lista::sessions::Open::CodexApp(_) => "aplikace Codex",
            lista::sessions::Open::Process(_) => "proces",
            lista::sessions::Open::Window { .. } => "okno nástroje",
            lista::sessions::Open::Nothing => "nic",
        };
        let st = match s.state { lista::sessions::State::Working { .. } => "pracuje", _ => "hotovo" };
        println!("{:<12} {:<8} {:<16} -> {}", s.agent.label(), st, kind, lista::jump::describe(&s.open));
    }
}
