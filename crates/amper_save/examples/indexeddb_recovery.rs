//! Build for wasm32-unknown-unknown, run wasm-bindgen --target web, then
//! await check_recovery() after initializing the module in a browser.
fn main() {}

#[cfg(target_arch = "wasm32")]
mod browser {
    use amper_save::{Format, Metadata, Snapshot, web};
    use wasm_bindgen::prelude::*;

    #[wasm_bindgen(inline_js = r#"
    export async function set_format(name, version) {
        const db = await new Promise((resolve, reject) => {
            const request = indexedDB.open(name);
            request.onsuccess = () => resolve(request.result);
            request.onerror = () => reject(request.error);
        });
        try {
            await new Promise((resolve, reject) => {
                const tx = db.transaction("slots", "readwrite");
                tx.oncomplete = resolve;
                tx.onabort = () => reject(tx.error);
                const store = tx.objectStore("slots");
                const request = store.get("a");
                request.onsuccess = () => {
                    const row = request.result;
                    const json = JSON.parse(new TextDecoder().decode(row[0]));
                    json[1].format = version;
                    row[0] = new TextEncoder().encode(JSON.stringify(json));
                    store.put(row, "a");
                };
            });
        } finally { db.close(); }
    }
    "#)]
    extern "C" {
        #[wasm_bindgen(catch)]
        async fn set_format(name: &str, version: u32) -> Result<(), JsValue>;
    }

    #[wasm_bindgen]
    pub async fn check_recovery() -> Result<(), JsValue> {
        let name = format!("recovery-test-{}", js_sys::Math::random());
        let save = |tick| Snapshot::new(tick, Metadata::default());
        for tick in [1, 2] {
            web::save(&name, "a", &save(tick), Format::Json)
                .await
                .map_err(JsError::from)?;
        }
        set_format(&name, 0).await?;
        let state = web::load(&name, "a").await.map_err(JsError::from)?;
        assert_eq!(state.tick, 1);
        assert_eq!(state.recovered_from, Some(std::io::ErrorKind::InvalidData));
        web::save(&name, "a", &save(3), Format::Json)
            .await
            .map_err(JsError::from)?;
        assert_eq!(web::load(&name, "a").await.map_err(JsError::from)?.tick, 3);
        set_format(&name, 2).await?;
        let error = web::save(&name, "a", &save(4), Format::Json)
            .await
            .unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        let error = web::load(&name, "a").await.err().unwrap();
        assert_eq!(error.kind(), std::io::ErrorKind::Unsupported);
        Ok(())
    }
}
