//! Write scopes: tasks whose scopes overlap do not run together.

/// The fixed leading folders of a scope path. Case is ignored and a wildcard ends the path, both on the safe side.
fn parts(path: &str) -> Vec<String> {
    path.split(['/', '\\'])
        .filter(|part| !part.is_empty() && *part != ".")
        .take_while(|part| !part.contains(['*', '?', '[']))
        .map(str::to_lowercase)
        .collect()
}

/// Whether some path of one scope is, or lies under, a path of the other. An empty scope writes nothing.
pub fn overlaps(a: &[String], b: &[String]) -> bool {
    a.iter().any(|a| {
        let a = parts(a);
        b.iter().any(|b| a.iter().zip(parts(b)).all(|(a, b)| *a == b))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hit(a: &str, b: &str) -> bool {
        overlaps(&[a.into()], &[b.into()])
    }

    #[test]
    fn a_folder_holds_what_is_under_it() {
        assert!(hit("src", "src/a.rs") && hit("src\\Broker\\", "./src/broker/mod.rs"));
        assert!(hit("src/**", "src/a.rs") && hit(".", "docs") && hit("src/*.rs", "src/x"));
        assert!(!hit("src/a", "src/ab") && !hit("src", "docs"));
        assert!(!overlaps(&[], &["src".into()]));
    }
}
