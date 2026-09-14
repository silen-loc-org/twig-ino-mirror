mod new_version;
mod old_version;

#[allow(dead_code)]
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    pub semver: Semver,
}

impl Default for Version {
    fn default() -> Self {
        Self {
            semver: Semver::default(),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Semver {
    pub major: u32,
    pub minor: u32,
    pub patch: u32,
}

impl Default for Semver {
    fn default() -> Self {
        Self {
            major: 0,
            minor: 0,
            patch: 0,
        }
    }
}

pub fn get_version() -> Version {
    let old_version = old_version::find();
    new_version::determine(old_version, false)
}

pub fn run() {
    let version = get_version();
    println!("{:?}", version);
}
