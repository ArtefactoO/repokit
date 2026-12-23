use crate::config::DoctorConfig;
use std::process::Command;

pub fn run_doctor(cfg: &DoctorConfig) -> Result<(), String> {
    if cfg.tools.is_empty() {
        println!("doctor: no tools configured in .repokit.toml");
        return Ok(());
    }

    let mut missing_required = 0usize;
    for tool in &cfg.tools {
        let args = if tool.version_args.is_empty() {
            vec!["--version".to_string()]
        } else {
            tool.version_args.clone()
        };
        let output = Command::new(&tool.name).args(&args).output();
        match output {
            Ok(out) if out.status.success() => {
                let stdout = String::from_utf8_lossy(&out.stdout);
                let stderr = String::from_utf8_lossy(&out.stderr);
                let first_line = stdout
                    .lines()
                    .chain(stderr.lines())
                    .find(|l| !l.trim().is_empty())
                    .unwrap_or("ok")
                    .trim();
                let tag = if tool.required {
                    "required"
                } else {
                    "optional"
                };
                println!("  [OK]   {:<26} ({tag}) {first_line}", tool.name);
            }
            _ => {
                let hint = if tool.hint.is_empty() {
                    String::new()
                } else {
                    format!(" — install: {}", tool.hint)
                };
                if tool.required {
                    missing_required += 1;
                    println!("  [MISS] {:<26} (required){hint}", tool.name);
                } else {
                    println!("  [WARN] {:<26} (optional){hint}", tool.name);
                }
            }
        }
    }

    if missing_required > 0 {
        return Err(format!(
            "doctor: {missing_required} required tool(s) missing"
        ));
    }
    println!("doctor: environment ready ✓");
    Ok(())
}
