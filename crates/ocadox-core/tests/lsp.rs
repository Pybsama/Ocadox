//! Runs only where a Python language server is installed.

#[tokio::test]
async fn python_definitions_and_references() {
    if ocadox_core::lsp::server_for("a.py").is_none() {
        eprintln!("no Python language server installed; skipping");
        return;
    }
    let dir = std::env::temp_dir().join(format!("ocadox-lsp-{}", std::process::id()));
    std::fs::create_dir_all(dir.join("pkg")).unwrap();
    std::fs::write(dir.join("pkg/__init__.py"), "").unwrap();
    std::fs::write(dir.join("pkg/store.py"), "def save(item):\n    return item\n").unwrap();
    std::fs::write(dir.join("pkg/cache.py"), "class Cache:\n    def save(self, item):\n        return None\n").unwrap();
    std::fs::write(dir.join("app.py"), "from pkg.store import save\nfrom pkg.cache import Cache\n\nsave(1)\nCache().save(2)\nsave(3)\n").unwrap();

    let def = ocadox_core::lsp::lookup(&dir, "app.py", "save", Some(4), "definition").await.unwrap();
    println!("{def}");
    assert!(def.contains("pkg/store.py:1"), "{def}");
    let def2 = ocadox_core::lsp::lookup(&dir, "app.py", "save", Some(5), "definition").await.unwrap();
    assert!(def2.contains("pkg/cache.py:2"), "the method, not the function: {def2}");
    let refs = ocadox_core::lsp::lookup(&dir, "pkg/store.py", "save", None, "references").await.unwrap();
    println!("{refs}");
    assert!(refs.contains("app.py:4") && refs.contains("app.py:6") && !refs.contains("app.py:5"), "{refs}");
    let ty = ocadox_core::lsp::lookup(&dir, "app.py", "save", Some(4), "type").await.unwrap();
    assert!(ty.contains("item"), "{ty}");
    let _ = std::fs::remove_dir_all(&dir);
}
