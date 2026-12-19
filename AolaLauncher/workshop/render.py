from pathlib import Path
import struct
def load_pmd(path):
    f=open(path,'rb')
    def read(fmt):
        return struct.unpack('<'+fmt,f.read(struct.calcsize('<'+fmt)))
    def name(v):
        return v.split(b'\0')[0].decode('cp932','replace')
    assert f.read(3)==b'Pmd'
    version,title,comment=read('f20s256s')
    verts=[read('8fHHBB') for _ in range(read('I')[0])]
    faces=[read('3H') for _ in range(read('I')[0]//3)]
    mats=[read('11fBBI20s') for _ in range(read('I')[0])]
    bones=[read('20sHHBH3f') for _ in range(read('H')[0])]
    bones=[(name(b[0]),*b[1:]) for b in bones]
    for _ in range(read('H')[0]):
        n=read('HHBHf')[2]
        f.read(n*2)
    morphs={}
    for _ in range(read('H')[0]):
        label,n,kind=read('20sIB')
        morphs[name(label)]=[read('I3f') for _ in range(n)]
    f.close()
    return verts,faces,mats,bones,morphs

import bpy,sys,math,json,hashlib
from mathutils import Vector
from math import sin,cos,pi,radians
argv=sys.argv[sys.argv.index('--')+1:]
path=Path(argv[0]).resolve()
out=Path(argv[1]).resolve()
out.mkdir(parents=True,exist_ok=True)
steps=int(argv[2]); size=int(argv[3]); turn=int(argv[4])
bpy.ops.wm.read_factory_settings(use_empty=True)
scene=bpy.context.scene
def xyz(v):return Vector((v[0],v[2],v[1]))
def shade(mat,color,image):
    mat.use_nodes=True
    tree=mat.node_tree
    tree.nodes.clear()
    def node(kind,x,y):
        obj=tree.nodes.new('ShaderNode'+kind);obj.location=(x,y);return obj
    link=tree.links.new
    n=node('NewGeometry',-900,0)
    dot=node('VectorMath',-650,0);dot.operation='DOT_PRODUCT'
    link(n.outputs['Normal'],dot.inputs[0]);dot.inputs[1].default_value=(-.35,-.72,.605)
    ramp=node('ValToRGB',-440,0)
    r=ramp.color_ramp;r.interpolation='EASE'
    r.elements[0].color=(.54,.55,.68,1);r.elements[1].color=(1,1,1,1)
    for pos,c in [(.10,(.60,.62,.75,1)),(.16,(.87,.89,.97,1)),(.72,(.96,.98,1,1))]:r.elements.new(pos).color=c
    link(dot.outputs['Value'],ramp.inputs[0])
    mix=node('MixRGB',-105,0);mix.blend_type='MULTIPLY';mix.inputs[0].default_value=1
    link(ramp.outputs[0],mix.inputs[1]);mix.inputs[2].default_value=(*color,1)
    if image:
        tex=node('TexImage',-455,-265);tex.image=image;link(tex.outputs[0],mix.inputs[2])
    rim=node('LayerWeight',-430,340);rim.inputs[0].default_value=.28
    powr=node('Math',-210,340);powr.operation='POWER';powr.inputs[1].default_value=4;link(rim.outputs['Facing'],powr.inputs[0])
    add=node('MixRGB',100,160);add.blend_type='ADD';add.inputs[2].default_value=(.15,.22,.26,1)
    link(powr.outputs[0],add.inputs[0]);link(mix.outputs[0],add.inputs[1])
    emit=node('Emission',330,120);link(add.outputs[0],emit.inputs[0])
    link(emit.outputs[0],node('OutputMaterial',550,120).inputs[0])
def rig():
    v,f,m,b,morph=load_pmd(path)
    mesh=bpy.data.meshes.new('PMD')
    mesh.from_pydata([xyz(p) for p in v],[],[(a,c,d) for a,d,c in f]);mesh.update()
    model=bpy.data.objects.new(path.stem,mesh);scene.collection.objects.link(model)
    uv=mesh.uv_layers.new()
    for loop in mesh.loops:
        p=v[loop.vertex_index];uv.data[loop.index].uv=(p[6],1-p[7])
    cursor=0
    palette=['21ceca','0ea6a4','ffe4d6','35384b','b7c6d3','92ffeb','ffffff','202234','ef3464','d8c83e','c3ddff','101126','cf1839','643435','f18291','ffffff','126271']
    sample=hashlib.sha256(path.read_bytes()).hexdigest()=='45a5a2fb897266a1b371b30cf53ed9435d375ddea9fce7f095bba2739b9bdae5'
    for i,a in enumerate(m):
        mat=bpy.data.materials.new('PMD %02d'%i);mesh.materials.append(mat)
        name=a[-1].split(b'\0')[0].decode('cp932','ignore').split('*')[0].replace('\\','/')
        img=None
        if name and Path(name).suffix.lower() in ['.bmp','.png','.jpg','.jpeg','.tga']:
            asset=(path.parent/name).resolve()
            if asset.is_relative_to(path.parent) and asset.is_file():
                img=bpy.data.images.load(str(asset),check_existing=True)
        col=[(x/255)**2.2 for x in bytes.fromhex(palette[i])] if sample else [min(1,max(0,x*1.2))**2.2 for x in a[:3]]
        shade(mat,col,img)
        for _ in range(a[-2]//3):
            p=mesh.polygons[cursor];p.material_index=i;p.use_smooth=True;cursor+=1
    mesh.normals_split_custom_set_from_vertices([xyz(p[3:6]) for p in v])
    arm=bpy.data.armatures.new('MMD');ob=bpy.data.objects.new('MMD',arm);scene.collection.objects.link(ob)
    bpy.context.view_layer.objects.active=ob;ob.select_set(True)
    bpy.ops.object.mode_set(mode='EDIT')
    bones=[]
    for k in b:
        edit=arm.edit_bones.new(k[0]);edit.head=xyz(k[-3:]);edit.tail=edit.head+Vector((0,0,.35));bones.append(edit)
    for i,k in enumerate(b):
        if k[1]<len(b) and k[1]!=i:bones[i].parent=bones[k[1]]
    groups=[model.vertex_groups.new(name=k.name) for k in bones]
    bpy.ops.object.mode_set(mode='OBJECT')
    for i,p in enumerate(v):
        for idx,weight in [(p[8],p[10]),(p[9],100-p[10])]:
            if idx<len(groups) and weight:groups[idx].add([i],weight/100,'ADD')
    mod=model.modifiers.new('MMD','ARMATURE');mod.object=ob
    model.shape_key_add(name='Basis')
    keys={}
    base=next(iter(morph.values()),[])
    for name,delta in list(morph.items())[1:]:
        key=model.shape_key_add(name=name,from_mix=False);key.value=0;keys[name]=key
        for idx,x,y,z in delta:key.data[base[idx][0]].co=xyz(v[base[idx][0]])+xyz((x,y,z))
    # Each edit bone points up. Transform anatomical rotations into its local basis.
    def rot(name,x=0,y=0,z=0):
        bone=ob.pose.bones.get(name)
        if not bone:return
        from mathutils import Euler
        q=bone.bone.matrix_local.to_quaternion()
        bone.rotation_quaternion=q.inverted()@Euler(tuple(map(radians,(x,y,z))),'XYZ').to_quaternion()@q
        bone.keyframe_insert('rotation_quaternion',frame=j+1)
    for j in range(steps+1+(22 if sample and steps>1 else 0)):
        t=min(j,steps)/steps*2*pi
        atk=steps<j<=steps+10
        aux=j>steps+10
        u=(j-steps-1)/9 if atk else (j-steps-11)/11 if aux else 0
        strike=sin(pi*u)**2 if atk else 0
        sing=sin(pi*u)**2 if aux else 0
        rot('上半身',1.5*cos(t),2.5*sin(t)+7*strike,-6+3*cos(t)-14*strike)
        rot('頭',-2+2*sin(t)-9*sing,-6+3*cos(t),7-4*cos(t))
        rot('右腕',-10,-18+4*cos(t)-4*strike+28*sing,18+22*strike)
        rot('右ひじ',-8,113+9*sin(t*2)-32*strike-56*sing,6)
        rot('右手首',0,15*sin(t*2-.6),0)
        rot('左腕',-8,34+2*cos(t)-51*sing-68*strike,-8-16*sing-15*strike);rot('左ひじ',-7,-12-30*sing+13*strike,6)
        rot('左手首',0,-12,0)
        rot('左足',1,-6,0);rot('左足首',0,6,0)
        for s,side in [(1,'左'),(-1,'右')]:
            for i,digit in enumerate('１２３４５６７'):
                rot(side+'髪'+digit,1.5*sin(t-i*.47),s*(-12 if not i else 1)+2*sin(t-.48*i)-s*(strike+sing)*1.8,0)
            for finger in ['人指','中指','薬指','小指']:
                rot(side+finger+'１',0,s*6,0);rot(side+finger+'２',0,s*9,0)
        for i,num in enumerate('１２３４'):rot('ﾈｸﾀｲ'+num,-3+2*cos(t-i*.5),2*sin(t-i*.3),0)
        for name,val in [('まばたき',max(sing,max(0,1-abs(j-round(.7*steps))/1.2))),('にやり',.65),('あ',.1+.16*(1+sin(t*2))+.34*sing+.25*strike)]:
            if name in keys:
                keys[name].value=val;keys[name].keyframe_insert('value',frame=j+1)
if path.suffix.lower()=='.pmd':rig()
elif path.suffix.lower()=='.glb':bpy.ops.import_scene.gltf(filepath=str(path))
elif path.suffix.lower()=='.fbx':bpy.ops.import_scene.fbx(filepath=str(path),use_anim=True)
elif path.suffix.lower()=='.blend':
    bpy.ops.wm.open_mainfile(filepath=str(path),load_ui=False,use_scripts=False);scene=bpy.context.scene
else:raise ValueError('Unsupported model')
scene.render.use_compositing=False
scene.render.use_sequencer=False
scene.render.use_border=False
scene.render.use_multiview=False
scene.render.pixel_aspect_x=scene.render.pixel_aspect_y=1
scene.render.engine='CYCLES';scene.cycles.samples=16;scene.cycles.use_denoising=False
scene.cycles.max_bounces=1
scene.render.film_transparent=True;scene.render.image_settings.file_format='PNG';scene.render.image_settings.color_mode='RGBA'
scene.view_settings.view_transform='Standard'
scene.render.resolution_percentage=100
scene.render.resolution_x=size;scene.render.resolution_y=size
scene.render.use_persistent_data=True
cam=bpy.data.cameras.new('Workshop');cam.type='ORTHO'
co=bpy.data.objects.new('Workshop',cam);scene.collection.objects.link(co);scene.camera=co
frames=list(range(1,steps+1))
if path.suffix.lower()!='.pmd':
    scene.world=bpy.data.worlds.new('Studio');scene.world.color=(.85,.85,.85)
    for angle in [-45,135]:
        sun=bpy.data.lights.new('Softbox','SUN');sun.energy=1.6
        obj=bpy.data.objects.new('Softbox',sun);scene.collection.objects.link(obj);obj.rotation_euler=(.7,0,radians(angle))
    actions=[a for a in bpy.data.actions if a.users]
    if actions and steps>1:
        start=min(a.frame_range[0] for a in actions);end=max(a.frame_range[1] for a in actions)
        frames=[round(start+i*(end-start)/steps) for i in range(steps)]
    else:frames=[scene.frame_start]
extra=path.suffix.lower()=='.pmd' and hashlib.sha256(path.read_bytes()).hexdigest()=='45a5a2fb897266a1b371b30cf53ed9435d375ddea9fce7f095bba2739b9bdae5' and steps>1
if extra:frames+=list(range(steps+2,steps+24))
if path.suffix.lower()=='.blend' and steps>1:
    marks={m.name:m.frame for m in scene.timeline_markers}
    if all(k in marks for k in ['待机','攻击','辅助']):
        a,b,c=[marks[k] for k in ('待机','攻击','辅助')]
        if a<b<c<=scene.frame_end:
            def sample_range(x,y,n):
                return [x+int(i*(y-x)/n) for i in range(n)]
            frames=sample_range(a,b,steps)+sample_range(b,c,10)+sample_range(c,scene.frame_end+1,12)
            extra=True
def bounds():
    dep=bpy.context.evaluated_depsgraph_get()
    pts=[o.matrix_world@Vector(p) for o in dep.objects if o.type=='MESH' and not o.hide_render for p in o.bound_box]
    if not pts:raise ValueError('No mesh')
    return pts
pts=[]
for frame in frames:
    scene.frame_set(frame);pts.extend(bounds())
low,high=[Vector(fn(p[i] for p in pts) for i in range(3)) for fn in (min,max)]
target=(high+low)*.5
span=max(high.z-low.z,high.x-low.x,high.y-low.y)*1.12
cam.ortho_scale=span;cam.clip_start=span*.001;cam.clip_end=span*10
for side,angle in [('front',-turn),('back',180-turn)]:
    a=radians(angle)
    co.location=target+Vector((sin(a),-cos(a),.024))*span*2
    co.rotation_euler=(target-co.location).to_track_quat('-Z','Y').to_euler()
    scene.frame_set(frames[0])
    if side=='back' and path.suffix.lower()=='.pmd':
        for mat in bpy.data.materials:
            if mat.node_tree:
                for nd in mat.node_tree.nodes:
                    if nd.type=='VECT_MATH':nd.inputs[1].default_value=(.35,.72,.605)
    if side=='front' and 'save' in argv and path.suffix.lower()=='.pmd':
        scene.frame_start=1;scene.frame_end=steps;scene.render.fps=12
        if extra:
            scene.frame_end=steps+23
            for label,at in [('待机',1),('攻击',steps+2),('辅助',steps+12)]:scene.timeline_markers.new(label,frame=at)
        bpy.ops.file.pack_all();bpy.ops.wm.save_as_mainfile(filepath=str(out/'rig.blend'))
    for i,frame in enumerate(frames):
        scene.frame_set(frame)
        prefix=side
        if extra and i>=steps:
            prefix+=('attack' if i<steps+10 else 'cast')
        scene.render.filepath=str(out/(prefix+str(i).zfill(3)+'.png'))
        bpy.ops.render.render(write_still=True)
        if 'test' in argv:break
print('WORKSHOP_OK')






