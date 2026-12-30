"""Black-box test of the local StoneMesh Viewer window. Only post input to the child HWND."""
import ctypes as c, ctypes.wintypes as wt, subprocess as sp, os, sys,time,statistics,math
from pathlib import Path
from contextlib import contextmanager
u=c.windll.user32
u.SetProcessDpiAwarenessContext(c.c_void_p(-4))
root=Path(__file__).resolve().parents[1]
os.chdir(root)
exe=root/'dist/StoneMeshViewer.exe'
logs=root/'logs'
logs.mkdir(exist_ok=True)
test_appdata=logs/'test-appdata'
samples=root/'fixtures/Модели 01'
def title(h):
    s=c.create_unicode_buffer(512);u.GetWindowTextW(h,s,512);return s.value
def post(h,msg,key=0,x=0,y=0):
    assert u.PostMessageW(h,msg,key,(y<<16)|(x&65535))
def key(h,k):post(h,256,k)
def rect(h):
    r=wt.RECT()
    u.GetClientRect(h,c.byref(r))
    return r.right,r.bottom
def shot(h,name):
    time.sleep(.25)
    from PIL import Image
    w,hgt=rect(h)
    g=c.windll.gdi32
    dc=u.GetDC(h); mem=g.CreateCompatibleDC(dc)
    bm=g.CreateCompatibleBitmap(dc,w,hgt);old=g.SelectObject(mem,bm)
    assert u.PrintWindow(h,mem,3)
    buf=c.create_string_buffer(4*w*hgt)
    assert g.GetBitmapBits(bm,len(buf),buf)==len(buf)
    im=Image.frombytes("RGB",(w,hgt),buf.raw,"raw","BGRX")
    g.SelectObject(mem,old);g.DeleteObject(bm);g.DeleteDC(mem);u.ReleaseDC(h,dc)
    im.save(logs/(name+'.png'))
    im.thumbnail((1000,620));im.save(logs/(name+'-preview.png'))
    return im
@contextmanager
def viewer(path,tag,*,close_with_escape=True,settle=.35):
    (test_appdata/'StoneMeshViewer').mkdir(parents=True,exist_ok=True)
    saved=test_appdata/'StoneMeshViewer'/'settings.ini'
    if saved.exists():saved.unlink()
    with open(logs/(tag+'.txt'),'w')as f:
        p=sp.Popen([exe,path],stderr=f,env=dict(os.environ,STONEMESH_TRACE='1',APPDATA=str(test_appdata)))
        try:
            for i in range(120):
                h=u.FindWindowW('StoneMeshViewer',None)
                pid=wt.DWORD()
                if h:u.GetWindowThreadProcessId(h,c.byref(pid))
                if h and pid.value==p.pid and u.IsWindowVisible(h) and ' — ' in title(h):break
                time.sleep(.05)
            else:raise RuntimeError('No viewer '+str(p.poll()))
            time.sleep(settle)
            yield h,p
            if close_with_escape:key(h,27)
            assert p.wait(4)==0
        finally:
            if p.poll() is None:p.terminate();p.wait()
def hover_panel(h,x,y):
    # Re-enter the auto-hidden panel before each synthetic interaction.
    post(h,512,0,x,0)
    post(h,512,0,x,y)

def close_corner():
    with viewer(samples,'close-corner',close_with_escape=False) as (h,p):
        w,_=rect(h)
        post(h,512,0,w-1,0)
        shot(h,'close-corner')
        hover_panel(h,w-1,0)
        post(h,513,1,w-1,0)
        post(h,514,0,w-1,0)
        assert p.wait(2)==0
    print('Corner close OK')
def check_icon(h):
    # Both task switching and the small title bar icon use the window class.
    u.GetClassLongPtrW.restype=c.c_size_t
    assert u.GetClassLongPtrW(h,-14), 'Missing large window icon'
    assert u.GetClassLongPtrW(h,-34), 'Missing small window icon'

def run():
    with viewer(samples/'Ваза 1.obj','smoke') as (h,p):
        print(title(h),rect(h))
        check_icon(h)
        from PIL import ImageChops
        plain=shot(h,'obj-plain')
        key(h,67);mesh=shot(h,'obj')
        w,hgt=plain.size
        stats=(0,hgt-12,min(180,w),hgt)
        assert plain.crop(stats).getbbox()
        assert not ImageChops.difference(plain.crop(stats),mesh.crop(stats)).getbbox()
        assert ImageChops.difference(plain,mesh).crop((w//3,hgt//3,2*w//3,2*hgt//3)).getbbox()
        key(h,67);restored=shot(h,'obj-restored')
        assert not ImageChops.difference(plain,restored).getbbox()
        key(h,67)
        key(h,86);shot(h,'grey')
        key(h,39);shot(h,'fbx-grey');key(h,86);shot(h,'fbx')
        post(h,522,-120<<16);shot(h,'glb')
        post(h,522,120<<16|8);shot(h,'zoom')
        assert '3.glb' in title(h)
        key(h,39);shot(h,'gltf')
        for n in range(5,11):
            key(h,39);time.sleep(.12)
            assert f' {n}.' in title(h)
            if n in [6,9,10]:shot(h,'file'+str(n))
        w,hgt=rect(h)
        post(h,515,0,500,500);time.sleep(.2)
        assert rect(h)[0]<w
        post(h,515,0,500,500);time.sleep(.2)
        assert rect(h)==(w,hgt)
        hover_panel(h,200,125);shot(h,'strip')
        hover_panel(h,200,125);post(h,522,-120<<16);shot(h,'scrolled')
        hover_panel(h,60,120);post(h,513,0,60,120);time.sleep(.15);assert '3.glb' in title(h),title(h)
        hover_panel(h,45,57);post(h,513,0,45,57);time.sleep(.15);assert 'Кольцо' in title(h),title(h)
        shot(h,'folder')
        hover_panel(h,50,20);post(h,513,0,50,20);time.sleep(.15);assert '1.obj' in title(h)
        post(h,512,0,500,500)
        for down in (513,516):
            post(h,down,0,500,500);post(h,512,0,680,600);post(h,down+1,0,680,600)
        shot(h,'moved')
    events=[s.split() for s in (logs/'smoke.txt').read_text('utf8').splitlines() if s.startswith('shown ')]
    assert [int(e[2])for e in events[:10]]==list(range(10))
    assert [e[5]=='true' for e in events[:10]]==[n!=8 for n in range(10)]
    if (root/'fixtures/Blender').exists():
        with viewer(root/'fixtures/Blender','binary') as (h,p):
            key(h,67);shot(h,'binary')
        assert 'true' in next(s.split()[5] for s in (logs/'binary.txt').read_text('utf8').splitlines() if s.startswith('shown '))
    print('Smoke OK')
def dialog():
    p=sp.Popen([exe])
    try:
        for i in range(80):
            time.sleep(.05)
            h=0
            while True:
                h=u.FindWindowExW(0,h,'#32770',None)
                if not h:break
                pid=wt.DWORD()
                u.GetWindowThreadProcessId(h,c.byref(pid))
                if pid.value==p.pid:
                    print('Dialog',title(h))
                    post(h,16)
                    assert p.wait(4)==0
                    return
        raise RuntimeError('No file dialog')
    finally:
        if p.poll() is None:p.terminate();p.wait()
if __name__=='__main__':
    dialog()
    run()
    close_corner()
