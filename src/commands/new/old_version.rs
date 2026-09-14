use crate::commands::new::Semver;

use super::Version;

pub fn old_version_to_semver_git() -> Version {
    let repo = git2::Repository::open(".").unwrap();
    let tags = repo.tag_names(None).unwrap();
    let latest_tag = tags.iter().next();
    // no tag found
    let latest_tag = latest_tag.unwrap_or(Ok(Some("v0.0.0"))).unwrap().unwrap();

    let latest_tag = latest_tag.trim_start_matches("v");
    let parts = latest_tag.split('.').collect::<Vec<&str>>();

    let major: u32 = parts[0].parse().unwrap();
    let minor: u32 = parts[1].parse().unwrap();
    let patch: u32 = parts[2].parse().unwrap();

    Version {
        semver: Semver {
            major,
            minor,
            patch,
        },
    }
}

pub fn find() -> Option<Version> {
    Some(old_version_to_semver_git())
}
