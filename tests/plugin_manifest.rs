#[test]
fn plugin_manifest_matches_cargo_package() {
    let package_name = env!("CARGO_PKG_NAME");
    let manifest: serde_json::Value = serde_json::from_str(include_str!(concat!(
        env!("CARGO_MANIFEST_DIR"),
        "/package/plugin.json"
    )))
    .unwrap_or_else(|error| panic!("{package_name} package/plugin.json: {error}"));

    assert_eq!(
        manifest["id"].as_str(),
        Some(package_name),
        "{package_name} package/plugin.json id must match CARGO_PKG_NAME"
    );
    assert_eq!(
        manifest["version"].as_str(),
        Some(env!("CARGO_PKG_VERSION")),
        "{package_name} package/plugin.json version must match CARGO_PKG_VERSION"
    );
}
