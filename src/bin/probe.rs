//! Prints only the used percentages and reset times, never a sign-in.
use lista::limits::{self, Limits, LimitError, Window};

fn fmt(w: &Option<Window>) -> String {
    match w {
        Some(w) => {
            let left = w.resets_at.map(|t| t - std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64);
            match left {
                Some(s) if s > 0 => format!("{:>5.1} %  reset za {} h {:02} min", w.used_pct, s / 3600, s % 3600 / 60),
                _ => format!("{:>5.1} %", w.used_pct),
            }
        }
        None => "—".into(),
    }
}

fn show(name: &str, r: Result<Limits, LimitError>) {
    match r {
        Ok(l) => println!("{name:<12} 5h: {:<34} týden: {}", fmt(&l.short), fmt(&l.long)),
        Err(e) => println!("{name:<12} {e}"),
    }
}

fn main() {
    let a = limits::agent();
    if std::env::args().any(|x| x == "--renew-claude") {
        match limits::renew_claude_now(&a) {
            Ok(()) => println!("Claude: přihlášení obnoveno"),
            Err(e) => println!("Claude: obnova selhala ({e})"),
        }
    }
    show("Claude", limits::claude(&a));
    show("Codex", limits::codex(&a));
    show("Antigravity", limits::antigravity(&a));
}
