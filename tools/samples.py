"""Generate all synthetic assets locally, without touching user models."""
import math, json, struct, os, shutil, zlib
from pathlib import Path
root=Path(__file__).resolve().parents[1]/'fixtures'/'Модели 01'
root.mkdir(parents=True,exist_ok=True)
os.chdir(root)

def chunk(head,b):
    return struct.pack('>I',len(b))+head+b+struct.pack('>I',zlib.crc32(head+b))
def pattern(n):
    a=bytes([32,134,178]); b=bytes([244,180,66])
    rows=[b'\0'+((a*(n//8)+b*(n//8)) if i==0 else (b*(n//8)+a*(n//8)))*4 for i in range(2)]
    raw=b''.join(rows[(y*8//n)%2] for y in range(n))
    return b'\x89PNG\r\n\x1a\n'+chunk(b'IHDR',struct.pack('>2I5B',n,n,8,2,0,0,0))+chunk(b'IDAT',zlib.compress(raw))+chunk(b'IEND',b'')
png=pattern(512)
Path('tiles 01.png').write_bytes(png)
Path('материал.mtl').write_text('newmtl tiles\nKd 1 1 1\nmap_Kd tiles 01.png\n',encoding='utf8')
Path('missing.mtl').write_text('newmtl tiles\nmap_Kd missing.png\n')
def mesh(m,n,shape):
    points=[];uv=[];quads=[]
    for j in range(n+1):
        v=j/n; a=math.tau*v
        if shape==0:r,y=0.73+0.29*math.cos(a),0.29*math.sin(a)
        if shape==1:r,y=0.55+0.18*math.sin(1.7*a)+0.05*math.cos(5*a),1.9*v-0.95
        if shape==2:r,y=0.65+0.12*math.cos(3*a),1.6*v-0.8
        for i in range(m+1):
            u=i/m; t=math.tau*u
            points.append((r*math.cos(t),y,r*math.sin(t)))
            uv.append((u,v))
            k=j*(m+1)+i
            if j and i:quads.append([k-m-2,k-m-1,k,k-1])
    return points,uv,quads
def obj(path,geo,mtl=None):
    points,uv,quads=geo
    with open(path,'w',encoding='utf8') as f:
        if mtl:f.write(f'mtllib {mtl}\nusemtl tiles\n')
        for p in points:f.write('v %.6f %.6f %.6f\n'%p)
        for t in uv:f.write('vt %.6f %.6f\n'%t)
        for face in quads:f.write('f '+' '.join(f'{i+1}/{i+1}' for i in face)+'\n')
def gltf(path,geo,texture=True):
    points,uv,quads=geo
    binary=path.endswith('.glb')
    idx=[i for a,b,c,d in quads for i in (a,b,c,a,c,d)]
    blob=b''.join(struct.pack('<3f',*p) for p in points)+b''.join(struct.pack('<2f',*p) for p in uv)+struct.pack(f'<{len(idx)}I',*idx)
    n=len(points)
    views=[dict(buffer=0,byteOffset=o,byteLength=l) for o,l in [(0,n*12),(n*12,n*8),(n*20,len(idx)*4)]]
    acc=[dict(bufferView=0,componentType=5126,count=n,type='VEC3',min=[-2]*3,max=[2]*3),dict(bufferView=1,componentType=5126,count=n,type='VEC2'),dict(bufferView=2,componentType=5125,count=len(idx),type='SCALAR')]
    prim=dict(attributes=dict(POSITION=0,TEXCOORD_0=1),indices=2)
    doc=dict(asset=dict(version='2.0'),scene=0,scenes=[dict(nodes=[0,1] if binary else [0])],nodes=[dict(mesh=0),dict(mesh=0,translation=[1.6,0,0],scale=[.55]*3)],meshes=[dict(primitives=[prim])],bufferViews=views,accessors=acc)
    if texture:
        prim['material']=0
        doc.update(images=[dict(uri='tiles%2001.png')],textures=[dict(source=0)],materials=[dict(pbrMetallicRoughness=dict(baseColorTexture=dict(index=0)))])
        if binary:
            views.append(dict(buffer=0,byteOffset=len(blob),byteLength=len(png)))
            blob+=png
            doc['images']=[dict(bufferView=3,mimeType='image/png')]
    doc['buffers']=[dict(byteLength=len(blob))]
    if not binary:
        buf=Path(path).with_suffix('.bin')
        doc['buffers'][0]['uri']=buf.name
        buf.write_bytes(blob)
        Path(path).write_text(json.dumps(doc))
    else:
        s=json.dumps(doc).encode()
        s+=b' '*(-len(s)%4);blob+=b'\0'*(-len(blob)%4)
        Path(path).write_bytes(struct.pack('<4sIII4s',b'glTF',2,28+len(s)+len(blob),len(s),b'JSON')+s+struct.pack('<I4s',len(blob),b'BIN\0')+blob)
def fbx(path,geo,texture):
    points,uv,quads=geo
    xyz=','.join('%.6f'%c for p in points for c in p)
    ids=','.join(str(i) for a,b,c,d in quads for i in (a,b,c,-1-d))
    uvtext=','.join('%.6f'%t for p in uv for t in p)
    tex='''
 Material: 3, "Material::Tiles", "" {
  ShadingModel: "phong"
  Properties70: {
   P: "DiffuseColor", "Color", "", "A",1,1,1
  }
 }
 Texture: 4, "Texture::Tiles", "" {
  Type: "TextureVideoClip"
  FileName: "tiles 01.png"
  RelativeFilename: "tiles 01.png"
 }
''' if texture else ''
    con=' C: "OO",3,2\n C: "OP",4,3,"DiffuseColor"' if texture else ''
    Path(path).write_text(f'''; FBX 7.4.0 project file
FBXHeaderExtension:  {{
 FBXVersion: 7400
}}
Objects:  {{
 Geometry: 1, "Geometry::Body", "Mesh" {{
  Vertices: *{len(points)*3} {{ a: {xyz} }}
  PolygonVertexIndex: *{len(quads)*4} {{ a: {ids} }}
  LayerElementUV: 0 {{
   MappingInformationType: "ByVertice"
   ReferenceInformationType: "Direct"
   UV: *{len(uv)*2} {{ a: {uvtext} }}
  }}
 }}
 Model: 2, "Model::Body", "Mesh" {{
 }}
 {tex}
}}
Connections:  {{
 C: "OO",1,2
 C: "OO",2,0
 {con}
}}
''')
geo=mesh(56,32,1)
obj('Ваза 1.obj',geo,'материал.mtl')
fbx('Ваза 2.fbx',mesh(12,48,2),True)
gltf('Ваза 3.glb',mesh(40,40,0))
gltf('Ваза 4.gltf',mesh(8,48,2))
fbx('Ваза 5.fbx',mesh(22,16,0),False)
obj('Ваза 6.obj',geo,'missing.mtl')
gltf('Ваза 7.glb',geo,False)
gltf('Ваза 8.gltf',geo,False)
Path('Ваза 9.fbx').write_bytes(b'broken')
for i in range(10,26):obj(f'Ваза {i}.obj',mesh(i,32,i%3))
Path('Другие').mkdir(exist_ok=True)
obj('Другие/Кольцо.obj',mesh(90,50,0))
bench=root.parent/'Bench'
bench.mkdir(exist_ok=True)
os.chdir(bench)
Path('tiles 01.png').write_bytes(pattern(1024))
shutil.copyfile(root/'материал.mtl','материал.mtl')
for i in range(4):
    m=mesh(160,128,i%3)
    p='Model '+str(i)+['.obj','.fbx','.glb','.gltf'][i]
    [lambda:obj(p,m,'материал.mtl'),lambda:fbx(p,m,True),lambda:gltf(p,m),lambda:gltf(p,m)][i]()
    for k in range(i+4,48,4):shutil.copyfile(p,'Model '+str(k)+Path(p).suffix)

stress=root.parent/'Stress'
stress.mkdir(exist_ok=True)
os.chdir(stress)
Path('tiles 01.png').write_bytes(pattern(8192))
shutil.copyfile(root/'материал.mtl','материал.mtl')
for i in range(32):
    obj(f'Heavy {i}.obj',mesh(36,30,i%3),'материал.mtl' if i%4==0 else None)
