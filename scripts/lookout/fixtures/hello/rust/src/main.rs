use iii_sdk::{Error, InitOptions, RegisterFunction, register_worker};
use serde_json::{Value, json};

fn main() {
    let url = std::env::var("III_URL").expect("III_URL must be set");
    let iii = register_worker(&url, InitOptions::default());
    iii.register_function(
        "hello::rust",
        RegisterFunction::new_async(|_: Value| async { Ok::<_, Error>(json!({ "ok": true })) }),
    );
    // The SDK serves on its own thread, which does not keep the process alive.
    loop {
        std::thread::park();
    }
}
