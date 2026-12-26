//! Versioned material graphs. Wires carry three channels. Scalar sockets read red.
//! Vertex writes a world offset, absolute world normal and primary UV. Varying
//! interpolates a vertex expression into the fragment and light stages.
//! FragmentVarying evaluates once in the fragment and feeds either lighting
//! output. Give it a unique name, optionally ending in :float (red broadcast),
//! :vec2 (XY, zero Z) or :vec3 (default). Connect by node ID as usual.
//!
//! PerLight replaces connected direct lobes for each active light. LightDirection
//! points towards the light in world space, LightNormal includes decals, and
//! LightColor excludes LightAttenuation (shadow or distance and cone falloff).
//! LightDiffuse and LightSpecular are the stock attenuated contributions.
//! Light still multiplies the accumulated lobes. Neither alters ambient or glow.
//!
//! Resolve a set of typed overrides once with [Graph::parameters]. At submission
//! time call [Parameters::payload] with the current scene and pass its result to
//! [crate::Scene::mesh_with_payload]. Overrides never change shader source.
use crate::MaterialModule;
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};

/// Editable material graph whose connections reference nodes by numeric ID.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Graph {
    /// File format revision, currently 1.
    pub version: u32,
    /// Up to 256 operations keyed by their stable connection IDs.
    #[serde(deserialize_with = "graph_nodes")]
    pub nodes: BTreeMap<u32, Node>,
}

fn graph_nodes<'de, D: serde::Deserializer<'de>>(d: D) -> Result<BTreeMap<u32, Node>, D::Error> {
    let mut nodes = BTreeMap::<u32, Node>::deserialize(d)?;
    for node in nodes.values_mut() {
        if node.op == Op::Vertex && node.inputs.len() == 1 {
            node.inputs.resize(Op::Vertex.ports().len(), None);
        }
    }
    Ok(nodes)
}

/// One shader operation and its editable defaults on the graph canvas.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Node {
    /// Determines the input ports and how the node evaluates.
    pub op: Op,
    /// Horizontal and vertical editor canvas coordinates.
    pub position: [i32; 2],
    /// Source node IDs in port order, with none for disconnected inputs.
    pub inputs: Vec<Option<u32>>,
    /// Three-channel constant or parameter default, with scalar operations reading red.
    pub value: [f32; 3],
    /// Authored label used for parameters and named transfers. Connections use numeric IDs.
    pub name: String,
}
macro_rules! ops {
    ($($op:ident => [$($port:literal),*]),*) => {
        /// Shader graph operations, including stage outputs and inputs evaluated for each light.
        ///
        /// # Inputs and parameters
        ///
        /// - `Uv` reads the primary texture coordinates and sets Z to zero.
        /// - `Position` reads the world-space surface position.
        /// - `Normal` reads the surface normal before the lighting stage.
        /// - `Time` broadcasts the frame shader clock in seconds.
        /// - `Color` supplies the node’s constant RGB value.
        /// - `Parameter` exposes an RGB colour for per-instance overrides.
        /// - `VectorParameter` exposes three independently adjustable components.
        /// - `ScalarParameter` broadcasts one number across the wire.
        /// - `BoolParameter` broadcasts zero or one for a switch.
        /// - `Comment` annotates the canvas without supplying a shader input.
        /// - `Frame` groups nodes visually and cannot supply a wire value.
        ///
        /// # Texture and surface operations
        ///
        /// - `Texture` samples RGB from a named map or the base map when unnamed.
        /// - `Rotate` rotates UVs around (0.5, 0.5) by an angle in radians.
        /// - `Noise` evaluates procedural noise at the supplied UV coordinates.
        /// - `Fresnel` raises one minus the saturated view-normal cosine to the fifth power.
        /// - `NormalUnpack` decodes XY from red and green and reconstructs nonnegative Z.
        ///
        /// # Numbers and vectors
        ///
        /// Unless stated otherwise, arithmetic operates independently on each channel.
        ///
        /// - `Sin` and `Cos` evaluate angles in radians.
        /// - `Abs` removes the sign of each input value.
        /// - `Floor` rounds toward negative infinity.
        /// - `Fract` subtracts the floor, giving a fractional value in the range 0 to just below 1.
        /// - `Power` raises the absolute base to the supplied exponent.
        /// - `Min` and `Max` select the smaller and larger inputs respectively.
        /// - `Clamp` limits the input to the low and high bounds.
        /// - `SmoothStep` interpolates smoothly from zero to one between the bounds.
        /// - `Less` produces one where A is below B and zero elsewhere.
        /// - `Step` produces one where the value reaches or exceeds the edge.
        /// - `Select` chooses Yes when the condition’s red channel is at least 0.5.
        /// - `Compose` builds XYZ from the red channels of three inputs.
        /// - `SplitX`, `SplitY` and `SplitZ` broadcast the chosen component.
        /// - `Length` broadcasts the Euclidean vector length.
        /// - `Normalize` scales a vector toward unit length and leaves zero unchanged.
        /// - `Transform` multiplies a vector by the matrix whose columns are X, Y and Z.
        /// - `Add`, `Subtract` and `Multiply` compute the sum, difference and product.
        /// - `Divide` replaces divisors of magnitude below 0.000001 with positive 0.000001.
        /// - `Dot` broadcasts the scalar product.
        /// - `Cross` produces the vector perpendicular to both inputs in right-handed order.
        /// - `Mix` interpolates from A to B using the weight’s red channel.
        ///
        /// # Stages and lighting
        ///
        /// - `Vertex` can offset world position and replace the world normal and primary UV.
        /// - `Varying` interpolates a vertex result across the primitive.
        /// - `FragmentVarying` passes a named fragment result to the lighting stages.
        /// - `Pbr` supplies albedo, metallic, roughness, tangent-space normal and emission.
        /// - `PerLight` replaces connected diffuse and specular contributions for each light.
        /// - `Light` scales the accumulated diffuse and specular contributions.
        /// - `LightDirection` points toward the current light in world space.
        /// - `LightColor` supplies the light colour before attenuation.
        /// - `LightAttenuation` broadcasts the light’s attenuation factor.
        /// - `LightNormal` supplies the surface normal including decal changes.
        /// - `LightDiffuse` and `LightSpecular` expose the stock attenuated contributions.
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum Op { $($op),* }

        impl Op {
            /// All available operations in declaration order for building a node palette.
            pub const ALL: &'static [Self] = &[$(Self::$op),*];
            /// Input labels in the same order as the node’s connection slots.
            pub fn ports(self) -> &'static [&'static str] {
                match self { $(Self::$op => &[$($port),*]),* }
            }
        }
    }
}

ops! {
    Uv => [],
    Time => [],
    Color => [],
    Parameter => [],
    ScalarParameter => [],
    BoolParameter => [],
    VectorParameter => [],
    Position => [],
    Normal => [],
    Comment => [],
    Frame => [],
    Sin => ["X"],
    Cos => ["X"],
    Abs => ["X"],
    Floor => ["X"],
    Fract => ["X"],
    Power => ["Base", "Exponent"],
    Min => ["A", "B"],
    Max => ["A", "B"],
    Clamp => ["X", "Low", "High"],
    SmoothStep => ["X", "Low", "High"],
    Less => ["A", "B"],
    Select => ["Condition", "Yes", "No"],
    Compose => ["X", "Y", "Z"],
    Length => ["Vector"],
    Transform => ["Vector", "X", "Y", "Z"],
    SplitX => ["Vector"],
    SplitY => ["Vector"],
    SplitZ => ["Vector"],
    Step => ["Edge", "Value"],
    Rotate => ["UV", "Angle"],
    Vertex => ["Offset", "Normal", "UV"],
    Light => ["Diffuse", "Specular"],
    PerLight => ["Diffuse", "Specular"],
    LightDirection => [],
    LightColor => [],
    LightAttenuation => [],
    LightDiffuse => [],
    LightSpecular => [],
    LightNormal => [],
    FragmentVarying => ["Value"],
    Varying => ["Value"],
    Texture => ["UV"],
    Noise => ["UV"],
    Fresnel => [],
    NormalUnpack => ["RGB"],
    Normalize => ["Vector"],
    Add => ["A", "B"],
    Subtract => ["A", "B"],
    Multiply => ["A", "B"],
    Divide => ["A", "B"],
    Dot => ["A", "B"],
    Cross => ["A", "B"],
    Mix => ["A", "B", "Weight"],
    Pbr => ["Albedo", "Metallic", "Roughness", "Normal", "Emission"]
}

impl Op {
    /// Whether instances can override this operation’s typed value.
    pub fn is_parameter(self) -> bool {
        matches!(
            self,
            Self::Parameter | Self::ScalarParameter | Self::BoolParameter | Self::VectorParameter
        )
    }

    /// Whether the node writes a shader stage result instead of feeding a wire.
    pub fn is_output(self) -> bool {
        matches!(
            self,
            Self::Pbr | Self::Vertex | Self::Light | Self::PerLight
        )
    }

    /// Whether this operation reads a value supplied for the light being evaluated.
    pub fn is_light_input(self) -> bool {
        matches!(
            self,
            Self::LightDirection
                | Self::LightColor
                | Self::LightAttenuation
                | Self::LightDiffuse
                | Self::LightSpecular
                | Self::LightNormal
        )
    }
}

/// Parameters have a declared type even though graph wires carry three
/// channels. Scalars and booleans broadcast to all channels.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum ParameterValue {
    /// Override an RGB parameter node without changing its shader source.
    Color(
        /// RGB values carried by the graph wire.
        [f32; 3],
    ),
    /// Override a vector parameter node while preserving all three wire channels.
    Vector(
        /// XYZ components in wire order.
        [f32; 3],
    ),
    /// Broadcast a number across all channels.
    Scalar(
        /// Value repeated on each channel.
        f32,
    ),
    /// Broadcast a switch across all channels.
    Bool(
        /// True maps to one and false to zero.
        bool,
    ),
}

impl ParameterValue {
    fn channels(self) -> [f32; 3] {
        match self {
            Self::Color(v) | Self::Vector(v) => v,
            Self::Scalar(v) => [v; 3],
            Self::Bool(v) => [if v { 1. } else { 0. }; 3],
        }
    }
}

/// Resolved values in live node ID order. Reuse with the same graph layout.
#[derive(Clone, Debug, PartialEq)]
pub struct Parameters {
    inline: crate::InstancePayload,
    extra: Vec<[f32; 4]>,
}

impl Parameters {
    /// Register once per distinct set per frame. The returned payload can be
    /// shared by instances in this scene until Scene::clear.
    pub fn payload(&self, scene: &mut crate::Scene) -> Result<crate::InstancePayload, String> {
        let mut result = self.inline;
        if !self.extra.is_empty() {
            let offset = scene.graph_values.len();
            // Store the base as an exact float in payload A. -2 distinguishes
            // the table from legacy inline overrides (-1) and stock looks.
            if offset + self.extra.len() > 1 << 24 {
                return Err("Graph parameter offset exceeds f32 precision".into());
            }
            result[0][3] = offset as f32;
            result[1][3] = -2.;
            scene.graph_values.extend_from_slice(&self.extra);
        }
        Ok(result)
    }
}

impl Node {
    /// Reads the typed default for parameter nodes, or none for other operations. Boolean
    /// values use a red-channel threshold of 0.5.
    pub fn parameter(&self) -> Option<ParameterValue> {
        Some(match self.op {
            Op::Parameter => ParameterValue::Color(self.value),
            Op::VectorParameter => ParameterValue::Vector(self.value),
            Op::ScalarParameter => ParameterValue::Scalar(self.value[0]),
            Op::BoolParameter => ParameterValue::Bool(self.value[0] >= 0.5),
            _ => return None,
        })
    }

    fn transfer_parts(&self) -> (&str, &str) {
        let name = self.name.trim();
        let (label, ty) = name.split_once(':').unwrap_or((name, "vec3"));
        (label.trim(), ty.trim())
    }

    // Keep arbitrary display names out of WGSL identifiers.
    fn transfer(&self, id: u32) -> (String, &str) {
        let (name, ty) = self.transfer_parts();
        let label: String = name
            .chars()
            .filter(char::is_ascii_alphanumeric)
            .take(48)
            .collect();
        (format!("transfer{id}_{label}"), ty)
    }

    fn emit(
        &self,
        id: u32,
        stage: Op,
        slots: &BTreeMap<u32, usize>,
        varyings: &BTreeMap<u32, usize>,
        code: &mut String,
    ) {
        use Op::*;
        let arg = |i: usize, d: &str| {
            self.inputs
                .get(i)
                .copied()
                .flatten()
                .map_or_else(|| d.to_owned(), |src| format!("sg{src}"))
        };
        let a = arg(0, "vec3(0.0)");
        let b = arg(1, "vec3(1.0)");
        let uv = arg(0, "vec3(v.uv, 0.0)");
        let [x, y, z] = self
            .parameter()
            .map_or(self.value, ParameterValue::channels);
        *code += &format!("    // node {id} {:?}\n", self.op);
        let expr = match self.op {
            Comment | Frame => "vec3(0.0)".into(),
            Position => "v.world".into(),
            Normal => "v.normal".into(),
            Uv => "vec3(v.uv, 0.0)".into(),
            Time => "vec3(frame.size_time.z)".into(),
            Parameter | VectorParameter | ScalarParameter | BoolParameter => {
                let default = format!("vec3<f32>({x:?}, {y:?}, {z:?})");
                match slots[&id] {
                    slot @ 0..=1 => {
                        let field = if slot == 0 { "a" } else { "b" };
                        format!("select({default}, v.payload_{field}.rgb, v.payload_b.w < 0.0)")
                    }
                    slot => format!("graph_parameter(v, {}u, {default})", slot - 2),
                }
            }
            Color => format!("vec3<f32>({x:?}, {y:?}, {z:?})"),
            Texture => {
                let map = if self.name.is_empty() {
                    "base_map".into()
                } else {
                    format!("graph_map{id}")
                };
                // Per-light execution can diverge across a pixel quad. Sample
                // through FragmentVarying for implicit derivatives and mipmaps.
                if matches!(stage, Vertex | PerLight) {
                    format!("textureSampleLevel({map}, surface_sampler, {uv}.xy, 0.0).rgb")
                } else {
                    format!("textureSample({map}, surface_sampler, {uv}.xy).rgb")
                }
            }
            Sin=>format!("sin({a})"),
            Cos=>format!("cos({a})"),
            Abs=>format!("abs({a})"),
            Floor=>format!("floor({a})"),
            Fract=>format!("fract({a})"),
            Power=>format!("pow(abs({a}), {b})"),
            Min=>format!("min({a}, {b})"),
            Max=>format!("max({a}, {b})"),
            Clamp=>format!("clamp({a}, {}, {})",arg(1,"vec3(0.0)"),arg(2,"vec3(1.0)")),
            SmoothStep=>format!("smoothstep({}, {}, {a})",arg(1,"vec3(0.0)"),arg(2,"vec3(1.0)")),
            Less=>format!("select(vec3(0.0),vec3(1.0),{a} < {b})"),
            Select=>format!("select({}, {b}, {a}.x >= 0.5)",arg(2,"vec3(0.0)")),
            Compose=>format!("vec3({a}.x, {b}.x, {}.x)",arg(2,"vec3(0.0)")),
            Length=>format!("vec3(length({a}))"),
            Transform=>format!("mat3x3<f32>({},{},{}) * {a}",arg(1,"vec3(1.0,0.0,0.0)"),arg(2,"vec3(0.0,1.0,0.0)"),arg(3,"vec3(0.0,0.0,1.0)")),
            SplitX=>format!("vec3({a}.x)"),
            SplitY=>format!("vec3({a}.y)"),
            SplitZ=>format!("vec3({a}.z)"),
            Step => format!("step({a}, {b})"),
            Rotate => format!("graph_rotate({uv}, {b}.x)"),
            Vertex => {
                if self.inputs[0].is_some() {
                    *code += &format!("    result.world += {a};\n    result.clip = frame.view_projection * vec4(result.world, 1.0);\n");
                }
                if let Some(Some(src)) = self.inputs.get(1) {
                    *code += &format!("    let len2 = dot(sg{src}, sg{src});\n    result.normal = select(v.normal, sg{src} * inverseSqrt(max(len2, 1e-10)), len2 > 1e-10);\n");
                }
                if let Some(Some(src)) = self.inputs.get(2) {
                    *code += &format!("    result.uv = sg{src}.xy;\n");
                }
                return;
            }
            FragmentVarying => {
                let (name, ty) = self.transfer(id);
                match (stage == Pbr, ty) {
                    (true, "float") => format!("{a}.x"),
                    (true, "vec2") => format!("{a}.xy"),
                    (true, _) => a,
                    (false, "float") => format!("vec3({name})"),
                    (false, "vec2") => format!("vec3({name}, 0.0)"),
                    (false, _) => name,
                }
            }
            LightDirection => "direction".into(),
            LightColor => "color".into(),
            LightAttenuation => "vec3(attenuation)".into(),
            LightDiffuse => "direct.diffuse".into(),
            LightSpecular => "direct.specular".into(),
            LightNormal => "v.normal".into(),
            PerLight => {
                let diffuse = arg(0, "direct.diffuse");
                let specular = arg(1, "direct.specular");
                *code += &format!("    return Lobes({diffuse}, {specular});\n");
                return;
            }
            Varying if stage == Vertex => {
                *code += &format!("    result.graph_v{} = {a};\n", varyings[&id]);
                return;
            }
            Varying => format!("v.graph_v{}", varyings[&id]),
            Light => {
                let diffuse = arg(0, "vec3(1.0)");
                *code += &format!("    return Lobes(direct.diffuse * {diffuse}, direct.specular * {b});\n");
                return;
            }
            Noise => format!("graph_noise({uv}.xy)"),
            Fresnel => "vec3(pow(1.0 - saturate(dot(normalize(v.normal), normalize(frame.eye.xyz - v.world))), 5.0))".into(),
            NormalUnpack => format!("graph_unpack({a})"),
            Normalize => format!("{a} * inverseSqrt(max(dot({a}, {a}), 1e-10))"),
            Add => format!("{a} + {b}"),
            Subtract => format!("{a} - {b}"),
            Multiply => format!("{a} * {b}"),
            Divide => format!("{a} / select({b}, vec3(1e-6), abs({b}) < vec3(1e-6))"),
            Dot => format!("vec3(dot({a}, {b}))"),
            Cross => format!("cross({a}, {b})"),
            Mix => format!("mix({a}, {b}, {}.x)", arg(2, "vec3(0.5)")),
            Pbr => {
                let base = arg(0, "albedo.rgb");
                let metal = arg(1, "vec3(0.0)");
                let rough = arg(2, "vec3(0.5)");
                let glow = arg(4, "vec3(0.0)");
                if let Some(src) = self.inputs[3] {
                    *code += &format!("    n = graph_normal(v, front, sg{src});\n");
                }
                *code += &format!("    let stamp = project_decals(receiver, DecalPaint({base}, n, saturate({rough}.x), {glow}, ao, saturate({metal}.x)), true);\n");
                return;
            }
        };
        *code += &format!("    let sg{id} = {expr};\n");
    }

    /// Creates a node at the given canvas position with disconnected ports and a default value
    /// of 0.5 per channel.
    pub fn new(op: Op, position: [i32; 2]) -> Self {
        Self {
            op,
            position,
            inputs: vec![None; op.ports().len()],
            value: [0.5; 3],
            name: String::new(),
        }
    }
}
pub(crate) const DEBUG_TERMS: &str = "graph_debug_terms";
pub(crate) const MAX_VARYINGS: usize = 4;

#[derive(Default)]
struct Stages {
    vertex: String,
    fragment: String,
    light: String,
    per_light: String,
    light_args: Transfers,
    per_light_args: Transfers,
}

#[derive(Default)]
struct Transfers {
    params: String,
    args: String,
}

impl Graph {
    /// Keep one record per line, independent of traversal order.
    pub fn json(&self) -> Result<String, serde_json::Error> {
        let mut rows = Vec::new();
        for (id, node) in &self.nodes {
            rows.push(format!("    \"{id}\": {}", serde_json::to_string(node)?));
        }
        Ok(format!(
            "{{\n  \"version\": {},\n  \"nodes\": {{\n{}\n  }}\n}}\n",
            self.version,
            rows.join(",\n")
        ))
    }
    /// Return dependencies first, with the PBR output last. Check loose islands too.
    pub fn order(&self) -> Result<Vec<u32>, String> {
        if self.version != 1 || self.nodes.len() > 256 {
            return Err("Expected version 1 and at most 256 nodes".into());
        }
        let mut names = BTreeSet::new();
        let mut root = None;
        let mut vertex = None;
        let mut light = None;
        let mut per_light = None;
        let mut transfers = BTreeSet::new();
        let mut done = BTreeSet::new();
        let mut order = vec![];
        for (&id, n) in &self.nodes {
            let legacy_vertex = n.op == Op::Vertex && n.inputs.len() == 1;
            if (!legacy_vertex && n.inputs.len() != n.op.ports().len())
                || !n.value.iter().all(|v| v.is_finite())
            {
                return Err(format!("Node {id}: invalid ports or value"));
            }
            if n.op.is_parameter() && (n.name.trim().is_empty() || !names.insert(&n.name)) {
                return Err(format!("Node {id}: need a unique parameter name"));
            }
            if n.op == Op::Vertex && vertex.replace(id).is_some() {
                return Err(format!("Node {id}: duplicate vertex output"));
            }
            if n.op == Op::PerLight && per_light.replace(id).is_some() {
                return Err(format!("Node {id}: duplicate per-light output"));
            }
            if n.op == Op::FragmentVarying {
                let (name, ty) = n.transfer_parts();
                if name.is_empty() || !transfers.insert(name) {
                    return Err(format!("Node {id}: need a unique fragment varying name"));
                }
                if !matches!(ty, "float" | "vec2" | "vec3") {
                    return Err(format!("Node {id}: expected float, vec2 or vec3"));
                }
            }
            if n.op == Op::Light && light.replace(id).is_some() {
                return Err(format!("Node {id}: duplicate light output"));
            }
            if n.op == Op::Pbr && root.replace(id).is_some() {
                return Err(format!("Node {id}: duplicate PBR output"));
            }
            for src in n.inputs.iter().flatten() {
                if self
                    .nodes
                    .get(src)
                    .is_none_or(|v| v.op.is_output() || matches!(v.op, Op::Comment | Op::Frame))
                {
                    return Err(format!("Node {id}: invalid source {src}"));
                }
            }
        }
        let root = root.ok_or("Missing PBR output")?;
        for _ in 0..self.nodes.len() {
            let before = done.len();
            for (&id, n) in &self.nodes {
                if id != root
                    && n.inputs.iter().flatten().all(|i| done.contains(i))
                    && done.insert(id)
                {
                    order.push(id)
                }
            }
            if done.len() + 1 == self.nodes.len() {
                order.push(root);
                return Ok(order);
            }
            if before == done.len() {
                break;
            }
        }
        let mut id = *self
            .nodes
            .keys()
            .find(|&&i| i != root && !done.contains(&i))
            .unwrap();
        let mut seen = BTreeSet::new();
        while seen.insert(id) {
            id = *self.nodes[&id]
                .inputs
                .iter()
                .flatten()
                .find(|i| !done.contains(*i))
                .unwrap()
        }
        Err(format!("Node {id}: cycle"))
    }
    /// Follow wires upstream of all stage outputs. Disconnected islands are still
    /// checked by order(), but never affect resources or instance slots.
    pub fn connected(&self) -> BTreeSet<u32> {
        let mut ids = BTreeSet::new();
        let mut stack: Vec<_> = self
            .nodes
            .iter()
            .filter_map(|(&id, n)| n.op.is_output().then_some(id))
            .collect();
        while let Some(id) = stack.pop() {
            if let Some(n) = self.nodes.get(&id)
                && ids.insert(id)
            {
                stack.extend(n.inputs.iter().flatten().copied());
            }
        }
        ids
    }

    /// Fragment body, kept available for source previews.
    pub fn wgsl(&self) -> Result<String, String> {
        Ok(self.stages()?.fragment)
    }

    fn stages(&self) -> Result<Stages, String> {
        use Op::*;
        let order = self.order()?;
        let live = self.connected();
        let slots: BTreeMap<_, _> = live
            .iter()
            .copied()
            .filter(|id| self.nodes[id].op.is_parameter())
            .enumerate()
            .map(|(slot, id)| (id, slot))
            .collect();
        let mut varyings = BTreeMap::new();
        for &id in &live {
            if self.nodes[&id].op == Varying {
                let slot = varyings.len();
                if slot >= MAX_VARYINGS {
                    return Err(format!(
                        "Node {id}: at most four interpolated vectors fit the portable layout"
                    ));
                }
                varyings.insert(id, slot);
            }
        }
        let mut stages = Stages::default();
        // A transfer is an extra root in its producing stage. Consumers
        // read its value without traversing or reevaluating its inputs.
        for (stage, code, mut transfers) in [
            (Vertex, &mut stages.vertex, None),
            (Pbr, &mut stages.fragment, None),
            (Light, &mut stages.light, Some(&mut stages.light_args)),
            (
                PerLight,
                &mut stages.per_light,
                Some(&mut stages.per_light_args),
            ),
        ] {
            let mut used = BTreeSet::new();
            for &id in order.iter().rev() {
                let n = &self.nodes[&id];
                if n.op == stage
                    || (stage == Vertex && varyings.contains_key(&id))
                    || (stage == Pbr && n.op == FragmentVarying && live.contains(&id))
                {
                    used.insert(id);
                }
                if !used.contains(&id)
                    || (stage != Vertex && n.op == Varying)
                    || (transfers.is_some() && n.op == FragmentVarying)
                {
                    continue;
                }
                if stage != PerLight && n.op.is_light_input() {
                    return Err(format!("Node {id}: {:?} requires a PerLight output", n.op));
                }
                for &src in n.inputs.iter().flatten() {
                    if transfers.is_none() && self.nodes[&src].op == FragmentVarying {
                        return Err(format!(
                            "Node {id}: fragment varying {src} can only feed lighting"
                        ));
                    }
                    if stage == Vertex && self.nodes[&src].op == Varying {
                        return Err(format!(
                            "Node {id}: varying {src} can only feed fragment or light inputs"
                        ));
                    }
                    used.insert(src);
                }
            }
            for &id in &order {
                if !used.contains(&id) {
                    continue;
                }
                let node = &self.nodes[&id];
                if node.op == FragmentVarying
                    && let Some(args) = transfers.as_deref_mut()
                {
                    let (name, ty) = node.transfer(id);
                    let wgsl = match ty {
                        "float" => "f32",
                        "vec2" => "vec2<f32>",
                        _ => "vec3<f32>",
                    };
                    args.params += &format!(", {name}: {wgsl}");
                    args.args += &format!(", sg{id}");
                }
                node.emit(id, stage, &slots, &varyings, code);
            }
        }
        Ok(stages)
    }
    /// Resolve typed overrides without compiling a new shader or material.
    pub fn parameters(&self, overrides: &[(&str, ParameterValue)]) -> Result<Parameters, String> {
        self.order()?;
        let mut values = BTreeMap::new();
        for &(name, value) in overrides {
            if values.insert(name, value).is_some() {
                return Err(format!("Duplicate instance parameter {name}"));
            }
        }
        let mut result = Parameters {
            inline: [[0.; 4]; 2],
            extra: Vec::new(),
        };
        for (slot, (node, default)) in self
            .connected()
            .into_iter()
            .filter_map(|id| {
                let node = &self.nodes[&id];
                node.parameter().map(|value| (node, value))
            })
            .enumerate()
        {
            let value = values.remove(node.name.as_str()).unwrap_or(default);
            if std::mem::discriminant(&value) != std::mem::discriminant(&default)
                || !value.channels().iter().all(|v| v.is_finite())
            {
                return Err(format!(
                    "Invalid parameter {}: expected a finite {default:?} value",
                    node.name
                ));
            }
            let [x, y, z] = value.channels();
            if slot < 2 {
                result.inline[slot][..3].copy_from_slice(&[x, y, z]);
            } else {
                result.extra.push([x, y, z, 0.]);
            }
        }
        if let Some(name) = values.keys().next() {
            return Err(format!("Unknown instance parameter {name}"));
        }
        result.inline[0][3] = 1.;
        result.inline[1][3] = -1.;
        Ok(result)
    }

    /// Legacy inline RGB overrides. For arbitrary layouts use
    /// Graph::parameters followed by Parameters::payload.
    pub fn payload(
        &self,
        overrides: &[(&str, [f32; 3])],
    ) -> Result<crate::InstancePayload, String> {
        let typed: Vec<_> = overrides
            .iter()
            .map(|&(name, v)| (name, ParameterValue::Color(v)))
            .collect();
        let params = self.parameters(&typed)?;
        if !params.extra.is_empty() && !overrides.is_empty() {
            let inline: Vec<_> = self
                .connected()
                .into_iter()
                .map(|id| &self.nodes[&id])
                .filter(|n| n.op.is_parameter())
                .take(2)
                .collect();
            if overrides
                .iter()
                .any(|(name, _)| !inline.iter().any(|n| n.name == *name))
            {
                return Err("Use Graph::parameters for out-of-line overrides".into());
            }
        }
        Ok(params.inline)
    }

    fn maps(&self) -> impl Iterator<Item = (u32, &Node)> {
        self.connected()
            .into_iter()
            .map(|id| (id, &self.nodes[&id]))
            .filter(|(_, n)| n.op == Op::Texture && !n.name.is_empty())
    }

    /// Check both complete shaders before saving from the editor.
    #[cfg(any(test, feature = "dev"))]
    pub fn validate_shaders(&self, preset: crate::Preset) -> Result<(), String> {
        let material = self.module()?;
        for gl in [false, true] {
            let source = material.wgsl_source(preset, gl);
            let diagnostic = |line: Option<u32>, message: String| {
                let backend = if gl { "WebGL2" } else { "WebGPU" };
                let location = line
                    .and_then(|line| node_at(&source, line))
                    .map_or_else(|| "stock shader".into(), |id| format!("Node {id}"));
                format!("{location} ({backend}): {message}")
            };
            let module = naga::front::wgsl::parse_str(&source).map_err(|e| {
                diagnostic(
                    e.location(&source).map(|l| l.line_number),
                    e.emit_to_string(&source),
                )
            })?;
            naga::valid::Validator::new(
                naga::valid::ValidationFlags::all(),
                naga::valid::Capabilities::empty(),
            )
            .validate(&module)
            .map_err(|e| {
                diagnostic(
                    e.location(&source).map(|l| l.line_number),
                    e.emit_to_string(&source),
                )
            })?;
        }
        Ok(())
    }
    /// Build once after edits. Both backend layouts use the stock texture budget.
    pub fn material(&self) -> Result<MaterialModule, String> {
        self.material_with(|_, _| Err("Use material_with to supply texture bytes".into()))
    }

    /// Resolve named PNG/KTX2 assets using the caller's project or pack.
    /// A map that feeds `NormalUnpack` is linear. Any other PNG is sRGB colour, and any other
    /// KTX2 file keeps the transfer function it was written with.
    pub fn material_with(
        &self,
        mut read: impl FnMut(u32, &str) -> Result<Vec<u8>, String>,
    ) -> Result<MaterialModule, String> {
        let mut module = self.module()?;
        for (id, n) in self.maps() {
            let bytes = read(id, &n.name).map_err(|e| format!("Node {id}: {e}"))?;
            let normal = self
                .connected()
                .into_iter()
                .map(|id| &self.nodes[&id])
                .any(|other| other.op == Op::NormalUnpack && other.inputs[0] == Some(id));
            let usage = if normal {
                amper_assets::TextureUsage::Normal
            } else if amper_assets::Ktx2::new(&bytes).is_ok_and(|map| !map.format().is_srgb()) {
                amper_assets::TextureUsage::Data
            } else {
                amper_assets::TextureUsage::Color
            };
            let texture = amper_assets::Texture::from_bytes(n.name.clone(), usage, &bytes)
                .map_err(|e| format!("Node {id}: {e}"))?;
            module.textures.push(texture.into());
        }
        Ok(module)
    }

    fn module(&self) -> Result<MaterialModule, String> {
        let mut module = MaterialModule::stock_opaque();
        let Stages {
            vertex,
            fragment: code,
            light,
            per_light,
            light_args,
            per_light_args,
        } = self.stages()?;
        let (before, rest) = module
            .source
            .split_once("    let stamp = project_decals(receiver,")
            .ok_or("Missing PBR hook")?;
        let (_, after) = rest.split_once('\n').ok_or("Missing decal call")?;
        let mut before = before.to_owned();
        for (stock, graph) in crate::geometry::STOCK_ENTRIES {
            before = before.replace(stock, graph);
        }
        module.source = format!(
            "{}{}{}\n{}",
            before,
            code,
            after,
            include_str!("graph_noise.wgsl")
        )
        .into();
        // Graphs always take the PBR path, including on unlit source meshes.
        for pass in &mut module.passes {
            if pass.debug_terms.is_some() {
                pass.debug_terms = Some(DEBUG_TERMS);
            }
        }
        if !vertex.is_empty() {
            module.source.to_mut().push_str(&format!(
                "\nfn amper_graph_vertex(v: Fragment) -> Fragment {{\n    var result = v;\n{vertex}    return result;\n}}\n"
            ));
            if self
                .nodes
                .values()
                .any(|n| n.op == Op::Vertex && n.inputs[0].is_some())
            {
                for pass in &mut module.passes {
                    pass.vertex_slack = f32::INFINITY;
                }
            }
        }
        if !per_light.is_empty() {
            let hook = "material_light(b,";
            if module.source.matches(hook).count() != 1 {
                return Err("Missing per-light hook".into());
            }
            let Transfers { params, args } = per_light_args;
            let call = format!("graph_per_light(v{args}, b,");
            module.source = module.source.replace(hook, &call).into();
            module.source.to_mut().push_str(&format!(
                r#"
fn graph_per_light(receiver: Fragment{params}, b: Brdf, direction: vec3<f32>, color: vec3<f32>, attenuation: f32, transmitted: f32) -> Lobes {{
    if (attenuation <= 0.0 && transmitted <= 0.0) || all(color == vec3(0.0)) {{
        return Lobes(vec3(0.0), vec3(0.0));
    }}
    var v = receiver;
    v.normal = b.n;
    let direct = material_light(b, direction, color, attenuation, transmitted);
{per_light}}}
"#
            ));
        }
        if !light.is_empty() {
            let Transfers { params, args } = light_args;
            let hook = "    return DebugTerms(b.base,";
            if !module.source.contains(hook) {
                return Err("Missing direct light hook".into());
            }
            let shade = format!(
                "    receiver.normal = n;\n    direct = graph_light(receiver, direct{args});\n{hook}"
            );
            module.source = module.source.replacen(hook, &shade, 1).into();
            module.source.to_mut().push_str(&format!(
                "\nfn graph_light(v: Fragment, direct: Lobes{params}) -> Lobes {{\n{light}}}\n"
            ));
        }
        for (i, (id, _)) in self.maps().enumerate() {
            if i >= 4 {
                return Err(format!(
                    "Node {id}: four graph maps fit the WebGL2 texture budget"
                ));
            }
            module.source.to_mut().push_str(&format!(
                "\n@group(1) @binding({}) var graph_map{id}: texture_2d<f32>;\n",
                i + 6
            ));
        }
        Ok(module)
    }
}

#[cfg(any(test, feature = "dev"))]
fn node_at(source: &str, line: u32) -> Option<u32> {
    let mut current = None;
    for text in source.lines().take(line as usize) {
        if let Some(rest) = text.trim().strip_prefix("// node ") {
            current = rest.split_whitespace().next()?.parse().ok();
        } else if !text.trim().starts_with("let sg")
            && !text.trim().starts_with("result.")
            && !text.trim().starts_with("return Lobes(")
            && !text.trim().starts_with("let len2 =")
            && !text.trim().starts_with("n = graph_normal")
            && !text
                .trim()
                .starts_with("let stamp = project_decals(receiver,")
        {
            current = None;
        }
    }
    current
}

#[cfg(test)]
mod tests {
    use super::*;
    const SAMPLE: &str = include_str!("../../../examples/editor/opal.shader.json");
    fn sample() -> Graph {
        serde_json::from_str(SAMPLE).unwrap()
    }
    #[test]
    fn stable() {
        let mut graph = sample();
        assert_eq!(graph.json().unwrap(), SAMPLE);
        graph.nodes.get_mut(&1).unwrap().position = [100, 200];
        let changed = graph.json().unwrap();
        assert_eq!(
            changed
                .lines()
                .zip(SAMPLE.lines())
                .filter(|(a, b)| a != b)
                .count(),
            1
        );
        assert_eq!(graph.wgsl().unwrap(), include_str!("opal.wgsl"));
    }
    #[test]
    fn diagnostics() {
        let mut g = sample();
        g.nodes.get_mut(&4).unwrap().inputs[0] = Some(6);
        assert!(g.wgsl().unwrap_err().contains("cycle"));
        g.nodes.get_mut(&4).unwrap().inputs[0] = Some(88);
        assert!(g.wgsl().unwrap_err().contains("Node 4"));
    }
    #[test]
    fn instance_and_map() {
        let mut graph = sample();
        let payload = graph.payload(&[("Jade", [0.1, 0.4, 0.6])]).unwrap();
        assert_eq!(&payload[1][..3], &[0.1, 0.4, 0.6]);
        assert!(graph.payload(&[("Missing", [0.; 3])]).is_err());
        let mut texture = Node::new(Op::Texture, [0; 2]);
        texture.name = "rock.png".into();
        graph.nodes.insert(8, texture);
        let mut unpack = Node::new(Op::NormalUnpack, [0; 2]);
        unpack.inputs[0] = Some(8);
        graph.nodes.insert(9, unpack);
        graph.nodes.get_mut(&7).unwrap().inputs[3] = Some(9);
        graph.validate_shaders(crate::Preset::Mobile).unwrap();
        assert!(graph.material().err().unwrap().contains("Node 8"));
        let mut png = Vec::new();
        let mut encoder = png::Encoder::new(&mut png, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[128, 128, 255, 255])
            .unwrap();
        let material = graph.material_with(|_, _| Ok(png.clone())).unwrap();
        assert_eq!(
            material.textures[0].texture.usage,
            amper_assets::TextureUsage::Normal
        );
        let json = graph.json().unwrap();
        assert_eq!(
            serde_json::from_str::<Graph>(&json)
                .unwrap()
                .json()
                .unwrap(),
            json
        );
    }
    #[test]
    fn linear_ktx2_maps_stay_linear() {
        use amper_assets::{Mip, Texture, TextureFormat, TextureUsage};
        let mut graph = sample();
        let mut map = Node::new(Op::Texture, [0; 2]);
        map.name = "rough.ktx2".into();
        graph.nodes.insert(8, map);
        // Roughness.
        graph.nodes.get_mut(&7).unwrap().inputs[2] = Some(8);
        for (usage, format) in [
            (TextureUsage::Data, TextureFormat::Rgba8),
            (TextureUsage::Color, TextureFormat::Rgba8Srgb),
        ] {
            let source = Texture {
                name: String::new(),
                usage,
                format,
                mips: vec![Mip {
                    width: 1,
                    height: 1,
                    bytes: vec![128; 4],
                }],
            };
            let bytes =
                amper_assets::encode_texture(&source, 1, &amper_assets::TexturePacking::Bc7)
                    .unwrap();
            let material = graph.material_with(|_, _| Ok(bytes.clone())).unwrap();
            let texture = &material.textures[0].texture;
            assert_eq!(texture.usage, usage);
            assert_eq!(texture.format.is_srgb(), format.is_srgb());
        }
    }
    fn validate(g: &Graph) {
        for preset in [
            crate::Preset::High,
            crate::Preset::Medium,
            crate::Preset::Mobile,
        ] {
            g.validate_shaders(preset).unwrap();
        }
    }
    #[test]
    fn disconnected_resources_do_not_affect_live_nodes() {
        let mut g = sample();
        let mut map = Node::new(Op::Texture, [0; 2]);
        map.name = "albedo.png".into();
        g.nodes.insert(8, map);
        g.nodes.insert(
            0,
            Node {
                name: "Unused".into(),
                ..Node::new(Op::Parameter, [0; 2])
            },
        );
        assert_eq!(
            g.material().unwrap().source,
            sample().material().unwrap().source
        );
        assert_eq!(g.payload(&[]).unwrap(), sample().payload(&[]).unwrap());
        g.nodes.get_mut(&7).unwrap().inputs[0] = Some(8);
        let mut unused = Node::new(Op::NormalUnpack, [0; 2]);
        unused.inputs[0] = Some(8);
        g.nodes.insert(9, unused);
        let mut bytes = vec![];
        let mut encoder = png::Encoder::new(&mut bytes, 1, 1);
        encoder.set_color(png::ColorType::Rgba);
        encoder
            .write_header()
            .unwrap()
            .write_image_data(&[128, 128, 255, 255])
            .unwrap();
        let m = g.material_with(|_, _| Ok(bytes.clone())).unwrap();
        assert_eq!(
            m.textures[0].texture.usage,
            amper_assets::TextureUsage::Color
        );
        g.nodes.get_mut(&7).unwrap().inputs[3] = Some(9);
        let code = g.wgsl().unwrap();
        assert!(code.contains("graph_normal(v, front, sg9)"));
        assert!(!include_str!("graph_noise.wgsl").contains("surface.texture_flags"));
    }

    #[test]
    fn webgl2_stages() {
        check_glsl(staged());
        check_glsl(toon());
    }

    fn check_glsl(graph: Graph) {
        use naga::{back::glsl, valid};
        let source = graph
            .material()
            .unwrap()
            .wgsl_source(crate::Preset::Mobile, true);
        let module = naga::front::wgsl::parse_str(&source).unwrap();
        let info =
            valid::Validator::new(valid::ValidationFlags::all(), valid::Capabilities::empty())
                .validate(&module)
                .unwrap();
        let options = glsl::Options {
            version: glsl::Version::new_gles(300),
            ..Default::default()
        };
        for (shader_stage, name) in [
            (naga::ShaderStage::Fragment, "forward"),
            (naga::ShaderStage::Vertex, "mesh_vertex"),
            (naga::ShaderStage::Vertex, "shadow_vertex"),
        ] {
            let pipeline = glsl::PipelineOptions {
                shader_stage,
                entry_point: name.into(),
                multiview: None,
            };
            let mut output = String::new();
            glsl::Writer::new(
                &mut output,
                &module,
                &info,
                &options,
                &pipeline,
                Default::default(),
            )
            .and_then(|mut w| w.write())
            .unwrap();
            assert!(output.contains("#version 300 es"));
        }
    }
    #[test]
    fn source_map() {
        let source = sample().wgsl().unwrap();
        assert_eq!(node_at(&source, 8), Some(4));
        assert_eq!(node_at(&source, 14), Some(7));
    }
    fn staged() -> Graph {
        let mut g = sample();
        for (id, op, name) in [
            (8, Op::ScalarParameter, "Specular"),
            (9, Op::BoolParameter, "Enabled"),
            (10, Op::VectorParameter, "Offset"),
        ] {
            let mut node = Node::new(op, [0; 2]);
            node.name = name.into();
            g.nodes.insert(id, node);
        }
        for (id, op, inputs) in [
            (11, Op::Vertex, vec![Some(10)]),
            (12, Op::Varying, vec![Some(9)]),
            (13, Op::Light, vec![Some(12), Some(8)]),
        ] {
            let mut node = Node::new(op, [0; 2]);
            node.inputs = inputs;
            g.nodes.insert(id, node);
        }
        g.nodes.get_mut(&7).unwrap().inputs[1] = Some(12);
        g
    }

    fn toon() -> Graph {
        use Op::*;
        let mut g = staged();
        for (id, op, inputs) in [
            (14, Normal, vec![]),
            (15, Uv, vec![]),
            (16, Texture, vec![15]),
            (17, FragmentVarying, vec![16]),
            (18, LightDirection, vec![]),
            (19, LightNormal, vec![]),
            (20, Dot, vec![19, 18]),
            (21, Step, vec![17, 20]),
            (22, LightColor, vec![]),
            (23, LightAttenuation, vec![]),
            (24, Multiply, vec![22, 23]),
            (25, Multiply, vec![24, 21]),
            (26, LightDiffuse, vec![]),
            (27, LightSpecular, vec![]),
            (28, Add, vec![26, 27]),
            (29, PerLight, vec![25, 28]),
        ] {
            let mut n = Node::new(op, [0; 2]);
            n.inputs = inputs.into_iter().map(Some).collect();
            g.nodes.insert(id, n);
        }
        g.nodes.get_mut(&11).unwrap().inputs = vec![None, Some(14), Some(15)];
        g.nodes.get_mut(&17).unwrap().name = "Threshold:float".into();
        g.nodes.get_mut(&13).unwrap().inputs[0] = Some(17);
        g
    }

    #[test]
    fn per_light_and_fragment_transfers() {
        let mut g = toon();
        validate(&g);
        let m = g.material().unwrap();
        let source = &m.source;
        // One call inside the loop covers the sun, four extra lights and every local light.
        let hook = "graph_per_light(v, sg17, b,";
        assert_eq!(source.matches(hook).count(), 1);
        let (_, lights) = source.split_once("slot < 5u + frame.point_meta.x").unwrap();
        assert!(lights.split_once("\n    }").unwrap().0.contains(hook));
        assert_eq!(source.matches("let sg16 = textureSample(").count(), 1);
        assert_eq!(source.matches("transfer17_Threshold: f32").count(), 2);
        assert!(source.contains("let sg17 = sg16.x;"));
        assert!(source.contains("let sg21 = step(sg17, sg20);"));
        assert!(source.contains("return Lobes(sg25, sg28);"));
        assert!(source.contains("result.normal = select(v.normal, sg14"));
        assert!(source.contains("result.uv = sg15.xy;"));
        assert!(m.passes.iter().all(|p| p.vertex_slack.is_finite()));
        for name in ["Tint", "Coords:vec2", "Tint:vec3"] {
            g.nodes.get_mut(&17).unwrap().name = name.into();
            validate(&g);
        }
        g.nodes.get_mut(&29).unwrap().inputs[1] = None;
        assert!(
            g.material()
                .unwrap()
                .source
                .contains("return Lobes(sg25, direct.specular);")
        );
    }

    #[test]
    fn stage_boundaries_and_names() {
        let mut g = toon();
        g.nodes.get_mut(&17).unwrap().name.clear();
        assert!(g.order().unwrap_err().contains("unique fragment varying"));
        g.nodes.get_mut(&17).unwrap().name = "Band:vec4".into();
        assert!(g.order().unwrap_err().contains("expected float"));
        g.nodes.get_mut(&17).unwrap().name = "Band".into();
        let mut duplicate = g.nodes[&17].clone();
        duplicate.name = "Band:vec2".into();
        g.nodes.insert(30, duplicate);
        assert!(g.order().unwrap_err().contains("unique fragment varying"));
        for (dst, src) in [(7, 17), (11, 17), (17, 18), (13, 18), (7, 18), (11, 18)] {
            let mut g = toon();
            g.nodes.get_mut(&dst).unwrap().inputs[0] = Some(src);
            assert!(g.wgsl().is_err());
        }
    }

    #[test]
    fn legacy_vertex_loads_with_optional_ports() {
        let original = staged();
        let loaded: Graph = serde_json::from_str(&original.json().unwrap()).unwrap();
        assert_eq!(loaded.nodes[&11].inputs, [Some(10), None, None]);
        assert_eq!(
            original.material().unwrap().source,
            loaded.material().unwrap().source
        );
    }

    #[test]
    fn typed_parameters_across_instances_and_frames() {
        use ParameterValue::*;
        let g = staged();
        let overrides = [
            ("Specular", Scalar(0.25)),
            ("Enabled", Bool(false)),
            ("Offset", Vector([-1., 0., 1.])),
        ];
        let params = g.parameters(&overrides).unwrap();
        let mut scene = crate::Scene::default();
        let first = params.payload(&mut scene).unwrap();
        let second = g.parameters(&[]).unwrap().payload(&mut scene).unwrap();
        assert_eq!(first[0][3], 0.);
        assert_eq!(second[0][3], 3.);
        assert_eq!(scene.graph_values[0], [0.25, 0.25, 0.25, 0.]);
        assert_eq!(scene.graph_values[1], [0.; 4]);
        assert_eq!(scene.graph_values[2], [-1., 0., 1., 0.]);
        assert_eq!(scene.graph_values[4], [1., 1., 1., 0.]);
        scene.clear();
        assert_eq!(params.payload(&mut scene).unwrap(), first);
        assert!(g.parameters(&[("Offset", Color([0.; 3]))]).is_err());
        assert!(g.parameters(&[("Enabled", Scalar(1.))]).is_err());
        assert!(g.parameters(&[("Specular", Scalar(f32::NAN))]).is_err());
        assert!(g.parameters(&[overrides[0], overrides[0]]).is_err());
    }

    #[test]
    fn graphs_interpolate_vertex_values_into_both_stages() {
        let mut g = staged();
        validate(&g);
        let material = g.material().unwrap();
        assert!(material.passes.iter().all(|p| p.vertex_slack.is_infinite()));
        let source = material.wgsl_source(crate::Preset::Mobile, true);
        assert!(source.contains("@location(10) graph_v0: vec3<f32>"));
        assert!(source.contains("result.world += sg10"));
        assert!(source.contains("result.graph_v0 = sg9"));
        assert_eq!(source.matches("let sg12 = v.graph_v0;").count(), 2);
        assert_eq!(source.matches("let sg9 =").count(), 1);
        assert!(source.contains("direct.diffuse * sg12, direct.specular * sg8"));
        g.nodes.insert(14, Node::new(Op::Texture, [0; 2]));
        g.nodes.get_mut(&12).unwrap().inputs[0] = Some(14);
        validate(&g);
        g.nodes.get_mut(&11).unwrap().inputs[0] = Some(12);
        assert!(g.wgsl().unwrap_err().contains("varying"));
    }

    #[test]
    fn output_and_annotation_nodes_cannot_feed_wires() {
        for op in [Op::Comment, Op::Frame, Op::Vertex, Op::Light, Op::PerLight] {
            let mut g = sample();
            g.nodes.insert(8, Node::new(op, [0; 2]));
            g.nodes.get_mut(&7).unwrap().inputs[0] = Some(8);
            assert!(g.order().unwrap_err().contains("invalid source"));
        }
    }

    #[test]
    fn both_layouts() {
        let mut g = sample();
        validate(&g);
        let mut last = 6;
        for (i, &op) in Op::ALL.iter().enumerate() {
            if op.is_parameter()
                || op.is_output()
                || op.is_light_input()
                || matches!(
                    op,
                    Op::Color | Op::Comment | Op::Frame | Op::Varying | Op::FragmentVarying
                )
            {
                continue;
            }
            let mut n = Node::new(op, [0; 2]);
            n.inputs.fill(Some(last));
            let id = i as u32 + 10;
            g.nodes.insert(id, n);
            let mut add = Node::new(Op::Add, [0; 2]);
            add.inputs = vec![Some(id), Some(last)];
            last = id + 100;
            g.nodes.insert(last, add);
        }
        g.nodes.get_mut(&7).unwrap().inputs.fill(Some(last));
        validate(&g);
    }
}
