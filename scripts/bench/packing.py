from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from time import monotonic, sleep
from urllib.request import Request, urlopen
from urllib.error import HTTPError
from threading import Event
from common import client_env
import ctypes, json, subprocess as sp

def reader(path):
    k = ctypes.WinDLL('kernel32', use_last_error=True)
    k.CreateFileW.restype = ctypes.c_void_p
    h = k.CreateFileW(str(path), 0x80000000, 7, None, 3, 0x80, None)
    if h == ctypes.c_void_p(-1).value:
        raise ctypes.WinError(ctypes.get_last_error())
    return lambda: k.CloseHandle(ctypes.c_void_p(h))

def scenario(side, count, mode, rounds):
    root = Path(f'{side}-{count}-{mode}')
    root.mkdir()
    repo = root/'gh-docs'
    client = root/'client'
    p = sp.Popen([str(Path(side+'.exe').resolve()),'serve','--data-dir',str(root),'--port','0',
                  '--admin-port','0','--shutdown-on-stdin-eof'],env=client_env(),stdin=sp.PIPE,
                 stdout=sp.PIPE,stderr=sp.DEVNULL)
    stats = Counter()
    try:
        url = json.loads(p.stdout.readline())['git']
        urlopen(url+'/readyz',timeout=20).read()
        req = Request(url+'/app/installations/42/access_tokens',data=b'{"permissions":{"contents":"write"}}',
                      headers={'Authorization':'Bearer azforge-app'})
        token = json.load(urlopen(req,timeout=20))['token']
        remote = url+'/octo/docs.git'
        def git(*args, cwd=client, check=True, **env):
            return sp.run(['git',*args],cwd=cwd,env=client_env(token,**env),capture_output=True,timeout=30,check=check)
        git('clone',remote,'client',cwd=root)
        readers = [root/f'reader{i}' for i in range(2)]
        for r in readers: git('clone',remote,r.name,cwd=root)
        tip=git('rev-parse','HEAD').stdout.strip()
        names = [f'batch-{i:04}' for i in range(count)]
        paths = [repo/'refs'/'heads'/name for name in names]
        expected = {tip+b' refs/heads/'+n.encode() for n in names}
        def listing():
            req=Request(remote+'/git-upload-pack',data=b'0014command=ls-refs\n0001000csymrefs\n0000',
                        headers={'Authorization':'Bearer '+token,'Git-Protocol':'version=2',
                                 'Content-Type':'application/x-git-upload-pack-request'})
            try:
                with urlopen(req,timeout=20) as response:
                    data=response.read()
            except HTTPError as error:
                return str(error.code)
            if b'0'*40+b' refs/' in data:
                return 'zero'
            if not expected.issubset({line[4:] for line in data.splitlines()}):
                return 'omitted'
            return 'ok'
        def fetch(r):
            result = git('fetch','--prune',cwd=r,check=False)
            if result.returncode:
                return 'fetch-503' if b'503' in result.stderr else 'fetch-zero' if b'0'*40 in result.stderr else 'fetch-other'
            got=git('for-each-ref','--format=%(objectname) %(refname)','refs/remotes/origin/batch-*',cwd=r).stdout
            if {line.replace(b'refs/remotes/origin/',b'refs/heads/') for line in got.splitlines()} != expected:
                return 'fetch-incomplete'
            return 'fetch-ok'
        with ThreadPoolExecutor(10) as pool:
            for i in range(rounds):
                for path in paths:
                    path.write_bytes(tip+b'\n')
                begin = monotonic()
                if mode == 'external':
                    pack = pool.submit(git,'pack-refs','--all',cwd=repo)
                fetches=[pool.submit(fetch,r) for r in readers]
                sleep(.12)
                pending = [pool.submit(listing) for _ in range(3)]
                if mode=='internal':
                    stop = Event()
                    def stream():
                        results=Counter()
                        while not stop.is_set():
                            results['load-'+listing()]+=1
                        return results
                    load = [pool.submit(stream) for _ in range(4)]
                    try:
                        git('push','origin',f'HEAD:refs/heads/push-{i}')
                        end=monotonic()+2
                        while paths[0].exists() and monotonic()<end: sleep(.01)
                    finally:
                        stop.set()
                    for task in load: stats.update(task.result())
                else:
                    pack.result()
                    print('PACK',side,count,round(monotonic()-begin,2))
                for task in fetches: stats[task.result()]+=1
                for task in pending: stats['listing-'+task.result()]+=1
                if paths[0].exists(): stats['skipped-packing']+=1
                else: stats['packed']+=1
        print('RESULT',side,count,mode,dict(stats))
    finally:
        p.stdin.close()
        p.wait(30)

for side in ['baseline','candidate']:
    scenario(side,1000,'internal',5)
    for count in [3000,10000]:
        scenario(side,count,'external',4)
