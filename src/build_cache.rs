//! What the build script asks about a CMake build folder it finds in place. A file of its own so the crate's tests
//! cover it too (a build script has none).

use std::path::Path;

/// Whether CMake's cache `cache` was written for a project other than the one in `src`. Cargo gives every checkout of
/// the workspace the same OUT_DIR under a shared target directory, and CMake refuses a build folder made for another.
pub fn made_for_another_source(cache: &str, src: &Path) -> bool {
    let Some(made_for) = cache
        .lines()
        .find_map(|line| line.strip_prefix("CMAKE_HOME_DIRECTORY:INTERNAL="))
    else {
        return false;
    };
    // CMake spells paths its own way, so compare what they name. One that no longer exists is another one.
    match (std::fs::canonicalize(made_for), std::fs::canonicalize(src)) {
        (Ok(made_for), Ok(src)) => made_for != src,
        _ => true,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_cmake_folder_made_for_these_sources_is_kept() {
        let here = Path::new(env!("CARGO_MANIFEST_DIR"));
        let spelled = here.display().to_string().replace('\\', "/");
        let cache = |home: &str| {
            format!("# CMake cache\nCMAKE_HOME_DIRECTORY:INTERNAL={home}\nCMAKE_BUILD_TYPE:STRING=Release\n")
        };
        assert!(!made_for_another_source(&cache(&spelled), here));
        assert!(!made_for_another_source(&cache(&spelled), &here.join("bin").join("..")));
        assert!(made_for_another_source(&cache(&format!("{spelled}/bin")), here));
        assert!(made_for_another_source(
            &cache(&format!("{spelled}/no-such-folder")),
            here
        ));
        // No cache yet: there is nothing to start again.
        assert!(!made_for_another_source("", here));
    }
}
