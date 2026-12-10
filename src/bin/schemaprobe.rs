// Today's activity, counts and shapes only (no project names, commands or logs).
fn main() {
    let t0 = std::time::Instant::now();
    let mut sc = lista::activity::Scanner::new();
    let d = sc.scan();
    let first = t0.elapsed();
    let t1 = std::time::Instant::now();
    let _ = sc.scan();
    println!("první sken {:?}, další {:?}", first, t1.elapsed());
    for a in ["Claude", "Codex", "Antigravity"] {
        let rs: Vec<_> = d.runs.iter().filter(|r| format!("{:?}", r.agent) == a).collect();
        println!("{a}: relací dnes {}, s tokeny {}, s nástroji {}, s kontextem {}, s akcí {}, s modelem {}, chybující {}, otevřitelných {}",
            rs.len(), rs.iter().filter(|r| r.tokens.is_some_and(|t| t > 0)).count(), rs.iter().filter(|r| r.tools.is_some_and(|t| t > 0)).count(),
            rs.iter().filter(|r| r.context.is_some()).count(), rs.iter().filter(|r| r.action.is_some()).count(), rs.iter().filter(|r| r.model.is_some()).count(),
            rs.iter().filter(|r| r.failed).count(), rs.iter().filter(|r| !matches!(r.open, lista::sessions::Open::Nothing)).count());
        if let Some(r) = rs.first() { println!("  nejnovější: model {:?}, kontext {:?}, akce {:?}", r.model, r.context.map(|c| c.round()), r.action.as_ref().map(|a| (a.kind, a.done))); }
    }
    println!("projektů s tokeny {}, kroků {}, chyb {} (vyřešených {})", d.buckets.len(), d.trace.len(), d.failures.len(), d.failures.iter().filter(|f| f.resolved).count());
    println!("Claude dnes {} tok., včera do stejné doby {} tok.", d.claude_today, d.claude_yesterday);
    let total: u64 = d.buckets.iter().map(|b| b.1.iter().sum::<u64>()).sum();
    println!("tokeny dnes v grafu celkem {}", total);
    if let Some(s) = d.trace.first() { println!("poslední krok: {:?} {} (trvání {:?} ms)", s.agent, s.verb, s.dur_ms); }
}
