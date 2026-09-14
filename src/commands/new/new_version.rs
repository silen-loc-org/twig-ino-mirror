use crate::commands::new::{Semver, Version};

pub fn determine(old_version: Option<Version>, auto: bool) -> Version {
    let old = old_version.unwrap_or(Version::default());

    let semver = find_next_semver(auto, &old);

    Version { semver }
}

fn find_next_semver(auto: bool, old_version: &Version) -> Semver {
    if auto {
        return find_via_git(old_version).semver;
    }
    // todo ask user
    Semver::default()
}

fn find_via_git(old_version: &Version) -> Version {
    // for no hard coded
    // find via git

    let mut old_major = old_version.semver.major;
    let mut old_minor = old_version.semver.minor;
    let mut old_patch = old_version.semver.patch;

    let repo = git2::Repository::open(".").unwrap();
    let latest_commit = repo.head().unwrap().peel_to_commit().unwrap();

    let msg = latest_commit.message().unwrap();

    // find fix, feat, perf, chore, and all version created with exclamation mark
    let mut part = msg.split(":");
    let prefix = part.next().unwrap_or_default();
    let major_minor_patch: IncrementType = match prefix {
        "feat" | "perf" => IncrementType::Minor,
        "feat!" | "fix!" | "chore!" => IncrementType::Major,
        "fix" => IncrementType::Minor,
        "chore" => IncrementType::Patch,
        _ => IncrementType::None,
    };

    if major_minor_patch != IncrementType::None {
        match major_minor_patch {
            IncrementType::Major => old_major += 1,
            IncrementType::Minor => old_minor += 1,
            IncrementType::Patch => old_patch += 1,
            IncrementType::None => {}
        }
    }

    let new_semver = Semver {
        major: old_major,
        minor: old_minor,
        patch: old_patch,
    };

    Version { semver: new_semver }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum IncrementType {
    Major,
    Minor,
    Patch,
    None,
}
