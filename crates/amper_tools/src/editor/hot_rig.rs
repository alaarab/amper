//! Bind names from the game to editor-owned animation resources.
use super::*;
use amper_anim::{GraphId, Play, RigConfig, RigId};
use std::collections::BTreeMap;

#[derive(serde::Deserialize)]
struct Binding {
    model: String,
    graph: String,
    layer: String,
}
pub(super) struct Rig {
    model: ModelId,
    graph: GraphId,
    layer: String,
    rig: RigId,
    played: Option<(u64, u64)>,
}
pub(super) fn load(cx: &mut InitCx<'_>, root: &Path) -> Result<BTreeMap<String, Rig>, Error> {
    let file = root.join("rigs.json");
    let mut rigs = BTreeMap::new();
    if !file.is_file() {
        return Ok(rigs);
    }
    let bindings: BTreeMap<String, Binding> = serde_json::from_slice(&std::fs::read(file)?)?;
    for (i, (name, b)) in bindings.into_iter().enumerate() {
        let model = ModelId(0x8100_0000 + i as u32);
        let path = root.join(b.model);
        let sidecar = path.with_extension("anim.json");
        let sidecar = sidecar.is_file().then(|| DataPath::new(sidecar));
        let data = amper_assets::read_model(&DataPath::new(path), sidecar.as_ref())?;
        cx.register_skinned_model(model, data)?;
        let graph = cx
            .anim
            .load_graph(&DataPath::new(root.join(b.graph)), &Default::default())?;
        cx.anim.layer(graph, &b.layer).ok_or("Missing rig layer")?;
        let rig = cx.anim.add_rig(model, graph, &RigConfig::default());
        if rig.0 == u32::MAX {
            return Err("Cannot bind game rig".into());
        }
        rigs.insert(
            name,
            Rig {
                model,
                graph,
                layer: b.layer,
                rig,
                played: None,
            },
        );
    }
    Ok(rigs)
}
impl Rig {
    pub(super) fn validate(
        &self,
        anim: &amper_anim::Anim,
        state: &amper_hot::RigState,
    ) -> Result<(), String> {
        if anim.layer(self.graph, &self.layer).is_none() {
            return Err(format!("Missing layer {}", self.layer));
        }
        if !state.clip.is_empty() && anim.clip(self.model, &state.clip).is_none() {
            return Err(format!("Missing clip {}", state.clip));
        }
        for key in state.params.keys() {
            if anim.param(self.graph, key).0 == u32::MAX {
                return Err(format!("Missing parameter {key}"));
            }
        }
        Ok(())
    }
    pub(super) fn draw(
        &mut self,
        cx: &mut PresentCx<'_>,
        xf: glam::Affine3A,
        state: &amper_hot::RigState,
    ) -> Result<(), String> {
        let anim = &mut cx.anim;
        let layer = anim.layer(self.graph, &self.layer).ok_or("Missing layer")?;
        if self.played != Some(state.token) && !state.clip.is_empty() {
            let clip = anim
                .clip(self.model, &state.clip)
                .ok_or_else(|| format!("Missing clip {}", state.clip))?;
            anim.rig(self.rig).play(
                layer,
                clip,
                &Play {
                    speed: state.speed,
                    blend: state.blend,
                    looped: true,
                    ..Default::default()
                },
            );
            self.played = Some(state.token);
        }
        for (key, value) in &state.params {
            let param = anim.param(self.graph, key);
            if param.0 == u32::MAX {
                return Err(format!("Missing parameter {key}"));
            }
            anim.rig(self.rig).set_param(param, *value);
        }
        anim.rig(self.rig).set_root(xf);
        cx.scene.skinned(
            self.model,
            amper_render::Lod::Lod0,
            self.rig,
            &Look::default(),
        );
        Ok(())
    }
}
