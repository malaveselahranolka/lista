//! Counts only: how many sessions per agent and state. No names or paths.
fn main() {
    let t0 = std::time::Instant::now();
    let all = lista::sessions::all();
    let ms = t0.elapsed().as_millis();
    for s in &all {
        let st = match s.state { lista::sessions::State::Working { since } => format!("working {} min", (now() - since) / 60), lista::sessions::State::Done { at } => format!("done {} min ago", (now() - at) / 60) };
        println!("{:<12} {:<22} branch:{} tokens:{}", s.agent.label(), st, s.branch.is_some(), s.tokens.is_some());
    }
    println!("{} sessions in {ms} ms", all.len());
}
fn now() -> i64 { std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64 }
