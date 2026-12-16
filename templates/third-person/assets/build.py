"""From engine root run scripts/build-courier [shape|surface|motion]."""
import bpy as b
import math as m
import sys
from pathlib import Path
from mathutils import Quaternion, Vector

root = Path(__file__).parent
stage = sys.argv[-1]
b.ops.wm.read_factory_settings(use_empty=True)
scene = b.context.scene
scene.render.fps = 30
palette = [(0.018,.045,.11),(.005,.48,.53),(1,.88,.65),(1,.32,.025),(1,.69,.06),(.003,.009,.023)]
materials = []
for i, color in enumerate(palette):
    mat = b.data.materials.new(str(i))
    mat.diffuse_color = (*((.55,)*3 if stage == 'shape' else color),1)
    materials.append(mat)
arm = b.data.armatures.new("Flight")
rig = b.data.objects.new("Pip",arm)
scene.collection.objects.link(rig)
b.context.view_layer.objects.active = rig
b.ops.object.mode_set(mode='EDIT')
def joint(name, pos, parent=None):
    bone = arm.edit_bones.new(name)
    bone.head = pos
    bone.tail = Vector(pos) + Vector((0,0,.1))
    if parent:
        bone.parent = arm.edit_bones[parent]
joint('root',(0,0,0))
joint('body',(0,0,.18),'root')
joint('scarf',(0,.27,.65),'body')
joint('head',(0,0,.68),'body')
for side in (-1,1):
    joint(f'wing{side}',(.28*side,0,.56),'body')
    joint(f'foot{side}',(.15*side,0,.14),'root')
b.ops.object.mode_set(mode='OBJECT')
parts = []
def oval(bone, color, location, scale, turn=(0,0,0), n=12):
    b.ops.mesh.primitive_uv_sphere_add(segments=n, ring_count=n//2, location=location, rotation=turn)
    obj = b.context.object
    obj.scale = scale
    b.ops.object.transform_apply(location=True, rotation=True, scale=True)
    obj.data.materials.append(materials[color])
    for poly in obj.data.polygons:
        poly.use_smooth = True
    for loop in obj.data.uv_layers.active.data:
        loop.uv = (color+.25,.5)
    obj.vertex_groups.new(name=bone).add(range(len(obj.data.vertices)),1,'REPLACE')
    parts.append(obj)

oval('body',0,(0,0,.425),(.32,.29,.35),n=20)
oval('body',2,(0,-.13,.41),(.27,.188,.284),n=16)
oval('head',1,(0,0,.89),(.38,.345,.332),n=20)
oval('head',0,(0,0,.905),(.40,.36,.095),n=20)
oval('head',3,(0,-.365,.80),(.106,.098,.046))
oval('body',4,(0,0,.655),(.376,.354,.132),n=16)
oval('scarf',4,(-.213,.392,.586),(.124,.055,.315),(.39,1.17,-.16))
oval('scarf',3,(-.123,.376,.501),(.095,.043,.217),(.36,.54,0))
oval('scarf',4,(0,.342,.665),(.135,.102,.124))
oval('head',1,(0,.181,1.228),(.103,.317,.089),(.52,0,0))
oval('head',4,(0,.32,1.245),(.074,.22,.052),(.3,0,0))
oval('head',4,(0,-.342,.965),(.16,.04,.033))
for s in (-1,1):
    oval(f'wing{s}',1,(s*.336,0,.423),(.098,.147,.226),(.23,-s*.37,0))
    oval(f'foot{s}',3,(s*.153,-.061,.085),(.137,.203,.085),(0,0,s*.14))
    for color,y,r in [(0,-.308,.164),(4,-.338,.147),(2,-.353,.121),(5,-.377,.071)]:
        oval('head',color,(s*.145,y,.942),(r,.032,r),n=16)
    oval('head',2,(s*.145-.023,-.408,.972),(.022,.012,.022),n=8)
b.ops.object.select_all(action='DESELECT')
for obj in parts:
    obj.select_set(True)
b.ops.object.join()
mesh = b.context.object
mesh.parent = rig
mesh.modifiers.new('Flight','ARMATURE').object = rig
print('Triangles',sum(len(p.vertices)-2 for p in mesh.data.polygons))
scene.render.engine = 'BLENDER_WORKBENCH'
scene.display.shading.color_type = 'MATERIAL'
scene.display.shading.light = 'STUDIO'
scene.display.shading.show_cavity = True
scene.render.resolution_x = scene.render.resolution_y = 320
scene.render.resolution_percentage = 100
b.ops.object.camera_add()
cam = scene.camera = b.context.object
cam.data.type = 'ORTHO'
cam.data.ortho_scale = 1.85

def render(name, x, y):
    cam.location = (x,y,2.15)
    cam.rotation_euler = (Vector((0,0,.67))-cam.location).to_track_quat('-Z','Y').to_euler()
    scene.render.filepath = str(root.parents[2]/'.scratch'/f'{name}.png')
    b.ops.render.render(write_still=True)

render('front',2,-5)
render('back',-2,5)
if stage == 'motion':
    rig.animation_data_create()
    for clip, frames, stride in [('idle',48,0),('walk',18,.21),('run',10,4/15),('jump',21,0)]:
        action = b.data.actions.new(clip)
        action.use_fake_user = True
        rig.animation_data.action = action
        for frame in range(frames+1):
            t = m.tau*frame/frames
            air = m.sin(t/2) if clip=='jump' else 0
            for bone in rig.pose.bones:
                name = bone.name
                sign = -1 if '-' in name else 1
                # A planted foot moves backwards at constant speed for half a cycle.
                # Four times the amplitude equals the distance travelled per cycle.
                phase=(frame/frames+(0 if sign>0 else .5))%1
                swing=stride*(1-4*phase if phase<.5 else -m.cos(m.tau*(phase-.5)))
                bone.location = (0,0,0)
                angle = 0
                axis = (1,0,0)
                if name=='body':
                    bone.location.y = .016*m.sin(t)+stride*.26*abs(m.sin(t))
                    angle = stride*(1.1 if clip=="run" else .46)-.16*air
                elif name=='head':
                    angle = .085*m.sin(t+.4)
                    axis = (0,0,1)
                elif name=='scarf':
                    angle = .12*m.sin(t+.6)+stride*2+air*.42
                elif name.startswith('wing'):
                    axis = (0,0,1) if air else (1,0,0)
                    angle = -sign*air*1.28 if air else swing*3.3+.09*m.sin(t)
                elif name.startswith('foot'):
                    lift = max(0,-m.sin(phase*m.tau))*stride
                    bone.location = (0,lift*(.85 if clip=="run" else .5)+air*.12,swing+air*.2*sign)
                    angle = lift*1.4 + air*sign*.35
                bone.rotation_quaternion = Quaternion(axis,angle)
                for path in ('location','rotation_quaternion'):
                    bone.keyframe_insert(path,frame=frame)
        scene.frame_set(1 if clip=="walk" else 0 if clip=="run" else frames//2)
        render(clip,4,-3)
        rig.animation_data.action = None
    b.ops.object.select_all(action='DESELECT')
    for obj in (mesh,rig):
        obj.select_set(True)
    b.ops.export_scene.gltf(filepath=str(root/'pip.glb'), use_selection=True, export_animation_mode='ACTIONS',
                            export_frame_range=False, export_materials='NONE', export_force_sampling=True)
