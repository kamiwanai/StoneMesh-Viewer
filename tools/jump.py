"""Exercise a direct jump while all prefetch workers are decoding 8K maps."""
import shutil
import tempfile
import time
from pathlib import Path
import check


def jump(tag="jump", require_priority=True):
    stress = check.root / 'fixtures/Stress'
    with tempfile.TemporaryDirectory(dir=stress.parent) as tmp:
        folder = Path(tmp)
        for sidecar in ('материал.mtl', 'tiles 01.png'):
            shutil.copyfile(stress/sidecar, folder/sidecar)
        for n in range(1, 26):
            sample = 'Heavy 1.obj' if n == 10 else 'Heavy 0.obj'
            shutil.copyfile(stress/sample, folder/f'Model {n}.obj')
        with check.viewer(folder, tag, settle=.01) as (h, _):
            assert check.rect(h)[0] >= 1440
            check.post(h, 512, 0, 100, 0)
            check.post(h, 512, 0, 1430, 140)
            check.post(h, 513, 1, 1430, 140)
            check.post(h, 514, 0, 1430, 140)
            log = check.logs / (tag+'.txt')
            deadline = time.monotonic()+6
            while time.monotonic() < deadline:
                rows = [line.split() for line in log.read_text('utf8').splitlines()]
                shown = [r for r in rows if r[0]=='shown' and r[2]=='9']
                started = [int(r[2])+1 for r in rows if r[0]=='dispatch' and r[1]=='9']
                if shown and (not require_priority or len(started)>=3):
                    break
                time.sleep(.01)
            assert shown and shown[-1][5]=='true'
            assert '10.obj' in check.title(h)
            if require_priority:
                assert started[0]==10 and sorted(started[1:3])==[9,11], started
            ms=float(shown[-1][4])
            print(tag,'first jobs',started[:3],'select to Present',ms,'ms')
            return ms


if __name__ == '__main__':
    jump()
