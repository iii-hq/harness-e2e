//! The Harness E2E app of the iii app (iPhone, iPad, Mac, Android).
//!
//! `native-ui/` builds one JavaScript bundle with `@iii-dev/native-ui`; the
//! build script embeds it when it could build it (`harness_native_ui`). This
//! module registers `e2e::native-ui`: its metadata is the descriptor the iii
//! app lists in the engine's Home, and its handler serves the bundle, which
//! then calls the `e2e::dashboard::*` functions the Console page uses.

use iii_sdk::IIIClient;

pub const FUNCTION_ID: &str = "e2e::native-ui";
pub const BUNDLE_PATH: &str = "e2e/native.js";
/// The catalogue the app declares in `defineApp({ catalog })`: the same number on both sides.
pub const CATALOG: u32 = 7;
/// The iii app refuses a bigger bundle.
pub const MAX_BUNDLE_BYTES: usize = 1024 * 1024;

#[cfg(harness_native_ui)]
const BUNDLE: &str = include_str!(concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/native-ui/dist/native.js"
));

#[cfg(harness_native_ui)]
mod served {
    use std::sync::OnceLock;

    use iii_sdk::{Error, IIIClient, RegisterFunction};
    use schemars::JsonSchema;
    use serde::{Deserialize, Serialize};
    use serde_json::{json, Value};
    use sha2::{Digest, Sha256};

    use super::{BUNDLE, BUNDLE_PATH, CATALOG, FUNCTION_ID};

    #[derive(Debug, Deserialize, JsonSchema)]
    pub(super) struct AssetRequest {
        /// The bundle's path, as the descriptor names it.
        pub path: String,
    }

    #[derive(Debug, Clone, Serialize, JsonSchema)]
    pub(super) struct Asset {
        pub content: String,
        /// sha256 of the content's UTF-8 bytes, lowercase hex.
        pub hash: String,
        pub size: usize,
    }

    pub(super) fn hash() -> &'static str {
        static HASH: OnceLock<String> = OnceLock::new();
        HASH.get_or_init(|| format!("{:x}", Sha256::digest(BUNDLE.as_bytes())))
    }

    pub(super) fn descriptor() -> Value {
        json!({
            "internal": true,
            "native_ui": {
                "v": 1,
                "app": {
                    "title": "Harness E2E",
                    "icon": "flask-conical",
                    "blurb": "Did the latest Harness change make it better? The verdict, what moved, and why."
                },
                "bundle": { "path": BUNDLE_PATH, "hash": hash(), "size": BUNDLE.len() },
                "catalog": CATALOG,
                "dev": false
            }
        })
    }

    pub(super) fn asset(path: &str) -> Result<Asset, Error> {
        if path != BUNDLE_PATH {
            return Err(Error::Handler(format!("UNKNOWN_NATIVE_UI_ASSET: {path}")));
        }
        Ok(Asset {
            content: BUNDLE.to_owned(),
            hash: hash().to_owned(),
            size: BUNDLE.len(),
        })
    }

    pub(super) fn register(iii: &IIIClient) {
        iii.register_function(
            FUNCTION_ID,
            RegisterFunction::new(|request: AssetRequest| asset(&request.path))
                .description("Serve the Harness E2E app to the iii app.")
                .metadata(descriptor()),
        );
    }
}

/// Registers the app when the build embedded it; without it the worker runs as before.
pub fn register(iii: &IIIClient) {
    #[cfg(harness_native_ui)]
    served::register(iii);
    #[cfg(not(harness_native_ui))]
    {
        let _ = iii;
        tracing::info!(
            function = FUNCTION_ID,
            "built without native-ui/dist/native.js: the iii app will not list the Harness E2E app"
        );
    }
}

#[cfg(all(test, harness_native_ui))]
mod tests {
    use super::served::{asset, descriptor, hash};
    use super::*;

    #[test]
    fn the_descriptor_is_one_the_iii_app_lists() {
        let d = descriptor();
        assert_eq!(d["internal"], true);
        let ui = &d["native_ui"];
        assert_eq!(ui["v"], 1);
        assert_eq!(ui["catalog"], CATALOG);
        assert_eq!(ui["dev"], false);
        let title = ui["app"]["title"].as_str().unwrap();
        assert!((1..=40).contains(&title.chars().count()));
        let blurb = ui["app"]["blurb"].as_str().unwrap();
        assert!((1..=120).contains(&blurb.chars().count()));
        assert_eq!(ui["app"]["icon"], "flask-conical");
        let path = ui["bundle"]["path"].as_str().unwrap();
        assert!(path.starts_with("e2e/") && path.ends_with(".js"));
        let digest = ui["bundle"]["hash"].as_str().unwrap();
        assert_eq!(digest.len(), 64);
        assert!(digest
            .chars()
            .all(|c| c.is_ascii_hexdigit() && !c.is_ascii_uppercase()));
        assert_eq!(ui["bundle"]["size"], BUNDLE.len());
    }

    #[test]
    fn the_bundle_is_a_native_ui_bundle_of_this_namespace() {
        assert!(BUNDLE.len() <= MAX_BUNDLE_BYTES);
        assert!(BUNDLE.contains("__vm_receive"));
        assert!(BUNDLE.contains("e2e::dashboard::release-overview-get"));
    }

    #[test]
    fn it_serves_the_bundle_and_nothing_else() {
        let served = asset(BUNDLE_PATH).unwrap();
        assert_eq!(served.content, BUNDLE);
        assert_eq!(served.hash, hash());
        assert_eq!(served.size, BUNDLE.len());
        let refused = asset("e2e/other.js").unwrap_err().to_string();
        assert!(
            refused.contains("UNKNOWN_NATIVE_UI_ASSET: e2e/other.js"),
            "{refused}"
        );
    }
}
