use std::path::PathBuf;

// Resolve overrides before Git enters the synthetic repository.
pub fn executable() -> PathBuf {
    match std::env::var_os("JV_TEST_GIT") {
        None => "git".into(),
        Some(value) => {
            let path = PathBuf::from(value);
            assert!(path.is_absolute(), "JV_TEST_GIT must be absolute");
            path
        }
    }
}
