//! Prints CPU, GPU and RAM load a few times (checks the sampler against Task Manager).
fn main() {
    let mut s = lista::system::Sampler::new();
    for _ in 0..4 {
        std::thread::sleep(std::time::Duration::from_secs(1));
        let t = std::time::Instant::now();
        let l = s.sample();
        println!("CPU {:>5.1} %  GPU {:>5}  RAM {:>5.1} % ({:.1}/{:.1} GB)  vzorek {} ms", l.cpu, l.gpu.map(|g| format!("{g:.1} %")).unwrap_or("—".into()), l.ram, l.ram_used_gb, l.ram_total_gb, t.elapsed().as_millis());
    }
}
