//! IndexedDB stores both generations in one transaction per slot.
use super::*;
use js_sys::{Array, Uint8Array};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = r#"
export async function transact(database,key,next,expected,valid) {
 const db=await new Promise((resolve,reject)=>{
   const r=indexedDB.open(database,1);
   r.onupgradeneeded=()=>r.result.createObjectStore("slots");
   r.onerror=()=>reject(r.error);
   r.onblocked=()=>reject(Error("database blocked"));
   r.onsuccess=()=>resolve(r.result);
 });
 try {
   return await new Promise((resolve,reject)=>{
     const tx=db.transaction("slots",next?"readwrite":"readonly");
     const store=tx.objectStore("slots");
     if(!key){
       const keys=store.getAllKeys();
       tx.onabort=()=>reject(tx.error);
       tx.oncomplete=()=>resolve(keys.result);
       return;
     }
     const req=store.get(key);
     let row;
     tx.onabort=()=>reject(tx.error || Error("concurrent save"));
     tx.oncomplete=()=>resolve(row);
     req.onsuccess=()=>{
       row=req.result || [null,null,0];
       if(next){
         if(row[2]!==expected){tx.abort();return;}
         store.put([next, valid?row[0]:row[1],expected+1],key);
       }
     };
   });
 } finally {db.close();}
}
"#)]
extern "C" {
    #[wasm_bindgen(catch)]
    async fn transact(
        database: &str,
        key: &str,
        next: JsValue,
        expected: f64,
        valid: bool,
    ) -> Result<JsValue, JsValue>;
}
fn error(e: JsValue) -> Error {
    Error::other(format!("IndexedDB {e:?}"))
}
async fn row(database: &str, key: &str) -> io::Result<Array> {
    check_slot(key)?;
    Ok(transact(database, key, JsValue::NULL, 0., false)
        .await
        .map_err(error)?
        .unchecked_into())
}
fn decode(value: JsValue) -> io::Result<Snapshot> {
    if value.is_null() {
        return Err(ErrorKind::NotFound.into());
    }
    let data = value
        .dyn_into::<Uint8Array>()
        .map_err(|_| invalid("invalid stored bytes"))?;
    if data.length() as usize > MAX_BYTES {
        return Err(invalid("save too large"));
    }
    Snapshot::decode(&data.to_vec())
}
/// Reads an IndexedDB slot and records recovery when a backup replaces missing or corrupt data.
///
/// # Errors
/// Fails on invalid slot names, storage errors, unsupported versions or unrecoverable data.
pub async fn load(database: &str, key: &str) -> io::Result<Snapshot> {
    let data = row(database, key).await?;
    match decode(data.get(0)) {
        Err(e)
            if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound)
                && !data.get(1).is_null() =>
        {
            let mut state = decode(data.get(1))?;
            state.recovered_from = Some(e.kind());
            Ok(state)
        }
        result => result,
    }
}
/// Writes a snapshot and retains the previous valid generation in one IndexedDB transaction.
///
/// # Errors
/// Fails if the slot name is invalid or either stored generation uses an unsupported format.
/// Concurrent changes, unsafe component replacement, encoding or database errors also prevent saving.
pub async fn save(database: &str, key: &str, state: &Snapshot, format: Format) -> io::Result<()> {
    let data = row(database, key).await?;
    match decode(data.get(1)) {
        Ok(previous) => state.check_replacement(&previous)?,
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::InvalidData) => (),
        Err(e) => return Err(e),
    }
    let valid = match decode(data.get(0)) {
        Ok(previous) => {
            state.check_replacement(&previous)?;
            true
        }
        Err(e) if matches!(e.kind(), ErrorKind::InvalidData | ErrorKind::NotFound) => false,
        Err(e) => return Err(e),
    };
    let bytes = state.encode(format)?;
    transact(
        database,
        key,
        Uint8Array::from(bytes.as_slice()).into(),
        data.get(2)
            .as_f64()
            .ok_or_else(|| invalid("missing generation"))?,
        valid,
    )
    .await
    .map_err(error)?;
    Ok(())
}

/// Enumerate metadata, isolating damaged slots from the rest of the menu.
pub async fn list(database: &str) -> io::Result<BTreeMap<String, io::Result<Metadata>>> {
    let keys: Array = transact(database, "", JsValue::NULL, 0., false)
        .await
        .map_err(error)?
        .unchecked_into();
    let mut entries = BTreeMap::new();
    for key in keys.iter().filter_map(|v| v.as_string()) {
        let meta = load(database, &key).await.map(|state| state.metadata);
        entries.insert(key, meta);
    }
    Ok(entries)
}
