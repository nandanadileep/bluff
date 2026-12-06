use std::process::{Command, Stdio};

/// Stops the Mac sleeping while `bluff` runs a long job. `caffeinate -w` exits
/// by itself when `bluff` does, even if `bluff` crashes or is killed. Other
/// systems, or a Mac without `caffeinate`, run as before.
pub fn keep_awake() {
    if !cfg!(target_os = "macos") {
        return;
    }
    let started = Command::new("caffeinate")
        .args(["-dims", "-w", &std::process::id().to_string()])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    if started.is_err() {
        println!("could not run caffeinate, so the Mac may sleep during a long run");
    }
}
