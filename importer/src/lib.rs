mod decode;
#[cfg(target_arch = "wasm32")]
mod host;
mod model;
mod set;

#[cfg(test)]
#[path = "../../tests/plugin_manifest.rs"]
mod plugin_manifest;
