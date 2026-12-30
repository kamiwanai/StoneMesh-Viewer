from check import *

class Memory(c.Structure):
    _fields_=[('size',wt.DWORD),('faults',wt.DWORD)]+[(s,c.c_size_t)for s in ('peak','current','a','b','c','d','e','f','private')]
def memory(p):
    mem=Memory();mem.size=c.sizeof(mem)
    assert c.windll.psapi.GetProcessMemoryInfo(wt.HANDLE(int(p._handle)),c.byref(mem),mem.size)
    return [round(x/2**20,2) for x in (mem.peak,mem.current,mem.private)]
def times(s,v):
    if not v:return
    print(s,len(v),'median',round(statistics.median(v),3),'p95',sorted(v)[math.ceil(.95*len(v))-1],'max',max(v))
def trace(tag):
    return [line.split() for line in (logs/(tag+'.txt')).read_text('utf8').splitlines()]
bench=root/'fixtures/Bench'
def cold():
    delays=[];shown=[];load=[]
    for i in range(24):
        tag='cold'+str(i)
        with viewer(bench/('Model '+str(i)+['.obj','.fbx','.glb','.gltf'][i%4]),tag) as (h,p):pass
        events=trace(tag)
        first=next(e for e in events if e[0]=='shown')
        assert first[2]==str(i) and first[3]=='false' and first[5]=='true'
        delays.append(float(first[4]));shown.append(round(int(first[1])/1000,3))
        load.append(float(next(e for e in events if e[0]=='loaded' and e[2]==str(i))[3]))
    times("cold load workers ms",load)
    times("cold select-present ms",delays)
    times("renderer init-present ms",shown)
def scroll(tag,interval,n,back):
    with viewer(bench,tag) as (h,p):
        print('size',rect(h),'initial memory MiB',memory(p))
        for i,k in enumerate([39]*n+[37]*back):
            key(h,k);time.sleep(interval)
        time.sleep(1.0)
        print('end',title(h),'memory peak/current/private MiB',memory(p))
        assert f'Model {(n-back)%48}.' in title(h)
    events=trace(tag)
    shown=[v for v in events if v[0]=='shown'][1:]
    targets=[v for v in events if v[0]=='target'][1:]
    assert len(targets)==n+back
    for v in events:
        if v[0]=='target':last=v[2]
        if v[0]=='shown':assert v[2]==last and v[5]=='true',v
    assert shown[-1][2]==targets[-1][2]
    print(tag,'targets',len(targets),'shown',len(shown),'max cache MiB',round(max(int(e[-1])for e in shown)/2**20,2))
    times('ready ms',[float(v[4])for v in shown if v[3]=='true'])
    times('miss ms',[float(v[4])for v in shown if v[3]=='false'])
    assert len([e for e in events if e[0]=='shown' and int(e[1])>=int(targets[-1][1])])==1
    assert any(e[0]=='idle' and int(e[1])>=int(targets[-1][1]) for e in events) or events[-1][0]=='shown'
    print('final target to present ms' ,shown[-1][4],'background after final target ms',max(0,(int(events[-1][1])-int(targets[-1][1]))/1000))
if __name__=='__main__':
    if 'cold' in sys.argv:cold()
    scroll('held',1/30,150,130)
    scroll('burst',.004,140,111)
