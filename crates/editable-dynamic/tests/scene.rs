// The shared example runs from two different manifest directories.
#[test]
fn dynamic_example_opens_the_checked_in_editor_scene() {
    let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../amper_client/examples/assets/editable.json");
    let scene = amper_edit::JsonScene::load_checked(&path).expect("load editable example");
    let finish = &scene.entities["center"].components["Finish"];
    assert!(matches!(
        &finish["shape"].value,
        amper_edit::Value::Choice { selected, .. } if selected == "Block"
    ));
}
