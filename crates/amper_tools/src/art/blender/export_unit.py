"""`amper art export`: the unit's .glb and animation sidecar from its saved .blend.

    blender -b UNIT.blend --python-exit-code 1 -P export_unit.py -- --job JOB

Writes into the job's export folder:
    <name>.glb        binary glTF 2.0: metres, +Y up, the unit's front along +Z (Blender's -Y).
                      The unit's meshes (see amper_art.py), its one skin, socket_* empties, and
                      one animation per configured clip, sampled at the job's frame rate.
    <name>.anim.json  the engine's animation sidecar: per clip its frame count, loop flag,
                      events (the action's pose markers and the configured events), strike
                      span and cycle speed. Not written for a unit without clips.
    report.json       what was exported: triangles, vertices, joints, clips, bounds, size.

Only the clips the job lists are exported, each from its configured action. With
`texture` set, every material is replaced by one material that embeds that PNG.
"""
import json
import math
import os
import struct
import sys

import bpy

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import amper_art  # noqa: E402

STEP = "export"

def reduce_part(obj, target):
    """Collapse in bind space. Blender interpolates deform weights and loop UVs."""
    count = amper_art.triangles(obj.data)
    if count <= target:
        return
    select([obj], obj)
    mod = obj.modifiers.new("LOD", "DECIMATE")
    mod.ratio = target / count
    mod.use_collapse_triangulate = True
    # Penalize collapsing seam vertices without splitting the surface open.
    seams = {v for edge in obj.data.edges if edge.use_seam for v in edge.vertices}
    for layer in obj.data.uv_layers:
        first = {}
        for loop, corner in zip(obj.data.loops, layer.data):
            vertex = loop.vertex_index
            uv = tuple(corner.uv)
            if first.setdefault(vertex, uv) != uv:
                seams.add(vertex)
    if seams:
        group = obj.vertex_groups.new(name="LOD seams")
        group.add(list(seams), 0.95, "REPLACE")
        group_name = group.name
        mod.vertex_group = group_name
        mod.invert_vertex_group = True
        mod.vertex_group_factor = 100
    bpy.ops.object.modifier_move_to_index(modifier=mod.name, index=0)
    bpy.ops.object.modifier_apply(modifier=mod.name)
    if seams:
        obj.vertex_groups.remove(obj.vertex_groups[group_name])
    if not obj.data.polygons:
        amper_art.fail(STEP, "export.lods: target too small for " + obj.name)


def make_lods(meshes, targets, start=0):
    levels = []
    for level, budget in enumerate(targets, start):
        parts = []
        for index, source in enumerate(meshes):
            obj = source.copy()
            obj.data = source.data.copy()
            bpy.context.scene.collection.objects.link(obj)
            stem = source.name.rsplit("_LOD", 1)[0] if start else "Part%d_%s" % (index, source.name.encode()[:32].decode(errors="ignore"))
            obj.name = obj.data.name = "%s_LOD%d" % (stem, level)
            parts.append(obj)
        # Reserve small features first, then divide the rest proportionally.
        sizes = [amper_art.triangles(obj.data) for obj in parts]
        floor = sum(min(n, 8) for n in sizes)
        if budget < floor:
            amper_art.fail(STEP, "export.lods: need at least %d triangles for these parts" % floor)
        ratio = min(1, (budget - floor) / max(1, sum(sizes) - floor))
        for obj, size in zip(parts, sizes):
            reduce_part(obj, min(size, 8) + int(max(0, size - 8) * ratio))
        actual = sum(amper_art.triangles(obj.data) for obj in parts)
        # A constrained part may stop early. Take the shortfall from larger
        # parts with room above the reserve, without removing small features.
        if actual > budget:
            for obj in sorted(parts, key=lambda part: -amper_art.triangles(part.data)):
                before = amper_art.triangles(obj.data)
                if before <= 8 or actual <= budget:
                    break
                reduce_part(obj, max(8, before - (actual - budget)))
                actual += amper_art.triangles(obj.data) - before
        if actual > budget:
            amper_art.fail(STEP, "LOD%d: decimation stopped at %d triangles (target %d)"
                           % (level, actual, budget))
        levels.append(parts)
    return levels



def select(objects, active):
    if bpy.context.object and bpy.context.object.mode != "OBJECT":
        bpy.ops.object.mode_set(mode="OBJECT")
    for obj in bpy.context.view_layer.objects:
        obj.select_set(False)
    for obj in objects:
        obj.hide_set(False)
        obj.select_set(True)
    bpy.context.view_layer.objects.active = active


def clip_actions(rig, clips):
    found = {}
    for clip in clips:
        action = bpy.data.actions.get(clip["action"])
        if action is None:
            names = sorted(a.name for a in bpy.data.actions)
            amper_art.fail(STEP, "clip %s: no action named %s in the saved scene (actions: %s)"
                           % (clip["name"], clip["action"], ", ".join(names) or "none"))
        found[clip["name"]] = action
    if found and rig is None:
        amper_art.fail(STEP, "art.json lists clips but the scene has no armature")
    return found


def nla_tracks(rig, actions):
    """One muted NLA track per clip, the form the glTF exporter turns into named animations."""
    data = rig.animation_data or rig.animation_data_create()
    data.action = None
    for track in list(data.nla_tracks):
        data.nla_tracks.remove(track)
    for name, action in actions.items():
        track = data.nla_tracks.new()
        track.name = name
        strip = track.strips.new(name, int(action.frame_range[0]), action)
        strip.name = name
        track.mute = True


def read_glb(path):
    with open(path, "rb") as handle:
        blob = handle.read()
    length = struct.unpack_from("<I", blob, 12)[0]
    return json.loads(blob[20:20 + length]), bytearray(blob[20 + length + 8:])


def write_glb(path, doc, binary):
    text = json.dumps(doc, separators=(",", ":")).encode()
    text += b" " * (-len(text) % 4)
    total = 12 + 8 + len(text) + 8 + len(binary)
    with open(path, "wb") as handle:
        handle.write(struct.pack("<4sII", b"glTF", 2, total))
        handle.write(struct.pack("<I4s", len(text), b"JSON") + text)
        handle.write(struct.pack("<I4s", len(binary), b"BIN\x00") + bytes(binary))


def embed_texture(path, name, png, extras, mask=None, strength=1, suffix=""):
    """Replaces every material with one that samples the embedded PNG."""
    doc, binary = read_glb(path)
    while len(binary) % 4:
        binary.append(0)
    doc.setdefault("bufferViews", []).append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(png)})
    binary += png
    while len(binary) % 4:
        binary.append(0)
    doc["buffers"] = [{"byteLength": len(binary)}]
    doc["images"] = [{"name": name, "mimeType": "image/png", "bufferView": len(doc["bufferViews"]) - 1}]
    doc["samplers"] = [{"magFilter": 9729, "minFilter": 9987, "wrapS": 33071, "wrapT": 33071}]
    doc["textures"] = [{"sampler": 0, "source": 0}]
    material = {
        "name": name + suffix, "doubleSided": False, "alphaMode": "OPAQUE",
        "pbrMetallicRoughness": {"baseColorTexture": {"index": 0}, "metallicFactor": 0.0, "roughnessFactor": 1.0},
    }
    if mask:
        doc["bufferViews"].append({"buffer": 0, "byteOffset": len(binary), "byteLength": len(mask)})
        binary += mask
        binary += bytes(-len(binary) % 4)
        doc["buffers"][0]["byteLength"] = len(binary)
        doc["images"].append({"name": name + "_mask", "mimeType": "image/png",
                              "bufferView": len(doc["bufferViews"]) - 1})
        doc["textures"].append({"sampler": 0, "source": 1})
        material.update(emissiveTexture={"index": 1}, emissiveFactor=[1, 1, 1])
    if extras:
        material["extras"] = extras
    doc["materials"] = [material]
    for mesh in doc.get("meshes", []):
        for primitive in mesh.get("primitives", []):
            primitive["material"] = 0
    doc.pop("extensionsUsed", None)
    doc.pop("extensionsRequired", None)
    if strength > 1:
        extension = "KHR_materials_emissive_strength"
        doc["extensionsUsed"] = [extension]
        material["extensions"] = {extension: {"emissiveStrength": strength}}
    write_glb(path, doc, binary)


def sidecar(job, actions, rig):
    out = {"version": 1, "fps": job["fps"], "clips": {}}
    for key in ("feet", "toes"):
        if job.get(key):
            out[key] = job[key]
    for clip in job["clips"]:
        action = actions[clip["name"]]
        count = amper_art.frames(action)
        start = action.frame_range[0]
        events = [{"name": m.name, "frame": float(m.frame - start)} for m in action.pose_markers]
        events += [{"name": e["name"], "frame": float(e["frame"])} for e in clip.get("events", [])]
        events.sort(key=lambda e: (e["frame"], e["name"]))
        entry = {"frames": count, "loop": bool(clip["loop"]), "events": events}
        if clip.get("strike") is not None:
            entry["strike"] = clip["strike"]
        if clip.get("cycle_speed") is not None:
            entry["cycle_speed"] = clip["cycle_speed"]
        out["clips"][clip["name"]] = entry
    return out


def main():
    job = amper_art.job()
    scene = bpy.context.scene
    scene.render.fps = job["fps"]
    scene.render.fps_base = 1.0
    out = job["export_dir"]
    os.makedirs(out, exist_ok=True)
    name = job["name"]

    rig = amper_art.find_rig(scene, job.get("armature"))
    meshes = amper_art.unit_meshes(scene, rig)
    if not meshes:
        amper_art.fail(STEP, "the saved scene has no mesh to export"
                       + (" bound to the armature %s" % rig.name if rig else ""))
    sockets = amper_art.sockets(scene, rig)
    actions = clip_actions(rig, job["clips"])
    dropped = sorted(a.name for a in bpy.data.actions if a not in actions.values())
    if rig is not None:
        nla_tracks(rig, actions)
        for bone in rig.pose.bones:
            bone.location = (0.0, 0.0, 0.0)
            bone.rotation_quaternion = (1.0, 0.0, 0.0, 0.0)
            bone.rotation_euler = (0.0, 0.0, 0.0)
            bone.scale = (1.0, 1.0, 1.0)
    scene.frame_set(0)

    atlas = None
    targets = job.get("lods") or []
    if job.get("bake"):
        from bake import bake
        levels = make_lods(meshes, targets[:1]) if targets else [meshes]
        atlas = bake(levels[0], job["bake"], select)
        levels.extend(make_lods(levels[0], targets[1:], start=1))
    else:
        levels = make_lods(meshes, targets) if targets else [meshes]
    meshes = levels[0]
    select(sum(levels, []) + sockets + ([rig] if rig else []), rig or meshes[0])
    path = os.path.join(out, name + ".glb")
    bpy.ops.export_scene.gltf(
        filepath=path, export_format="GLB", use_selection=True, export_yup=True, export_apply=False,
        export_texcoords=True, export_normals=True, export_tangents=False,
        export_materials="PLACEHOLDER" if atlas or job.get("texture") else "EXPORT",
        export_skins=rig is not None, export_all_influences=False, export_morph=False,
        export_animations=bool(actions), export_animation_mode="NLA_TRACKS", export_force_sampling=True,
        export_frame_range=False, export_frame_step=1, export_anim_slide_to_zero=True,
        export_optimize_animation_size=True, export_cameras=False, export_lights=False, export_extras=False)
    if atlas:
        base, mask, strength, suffix = atlas
        embed_texture(path, name, base, job.get("material_extras"), mask, strength, suffix)
    elif job.get("texture"):
        with open(job["texture"], "rb") as handle:
            embed_texture(path, name, handle.read(), job.get("material_extras") or {})

    if actions:
        amper_art.write_json(os.path.join(out, name + ".anim.json"), sidecar(job, actions, rig))

    bpy.context.view_layer.update()
    points = amper_art.world_points(meshes, stride_target=1 << 30)
    report = {
        "name": name,
        "meshes": {o.name: amper_art.triangles(o.data) for o in meshes},
        "triangles": sum(amper_art.triangles(o.data) for o in meshes),
        "vertices": sum(len(o.data.vertices) for o in meshes),
        "bones": len(rig.data.bones) if rig else 0,
        "sockets": [o.name for o in sockets],
        "clips": {n: amper_art.frames(a) for n, a in actions.items()},
        "dropped_actions": dropped,
        "height": round(max(p.z for p in points), 4),
        "lowest": round(min(p.z for p in points), 4),
        "radius": round(max(math.hypot(p.x, p.y) for p in points), 4),
        "glb_bytes": os.path.getsize(path),
    }
    amper_art.write_json(job["result"], report)
    print("AMPER_ART_DONE export %s: %d triangles, %d clips, %d bytes"
          % (name, report["triangles"], len(actions), report["glb_bytes"]))


main()
