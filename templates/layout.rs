//! Read the same transform the editor saves. The starter rebuilds on scene changes.
pub fn position(node: &str) -> Result<[f32; 3], String> {
    let scene: serde_json::Value = serde_json::from_str(include_str!("../scenes/main.json"))
        .map_err(|e| format!("scenes/main.json: {e}"))?;
    serde_json::from_value::<[f32; 3]>(scene[node]["transform"]["translation"].clone())
        .ok()
        .filter(|p| p.iter().all(|v| v.is_finite()))
        .ok_or_else(|| format!("scenes/main.json: restore {node} with a three-number translation"))
}
