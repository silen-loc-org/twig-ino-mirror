use std::error::Error;

const GUIDANCE: &str = include_str!("../../skills/ino-once/SKILL.md");

pub fn run() -> Result<(), Box<dyn Error>> {
    print!("{GUIDANCE}");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::GUIDANCE;

    #[test]
    fn guidance_documents_the_once_runtime_and_image_labels() {
        for requirement in [
            "LABEL remote=",
            "ino.deploy.server",
            "ino.deploy.host",
            "port 80",
            "`/up`",
            "`/storage`",
        ] {
            assert!(GUIDANCE.contains(requirement), "missing {requirement}");
        }
    }

    #[test]
    fn guidance_documents_release_preflight_and_safe_discovery() {
        for requirement in [
            "Cargo.toml",
            "Cargo.lock",
            "build.zig.zon",
            "Git working tree",
            "not guess",
            "INO_API_KEY",
            "Do not claim the app is live",
        ] {
            assert!(GUIDANCE.contains(requirement), "missing {requirement}");
        }
    }
}
