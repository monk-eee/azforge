from collections import Counter
from concurrent.futures import ThreadPoolExecutor
from pathlib import Path
from time import monotonic, sleep
from urllib.request import Request, urlopen
from urllib.error import HTTPError
from threading import Timer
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
        with ThreadPoolExecutor(5) as pool:
            for i in range(rounds):
                for path in paths:
                    path.write_bytes(tip+b'\n')
                if mode == 'held':
                    close = reader(paths[0])
                    git('pack-refs','--all',cwd=repo,GIT_TEST_LEGACY_DELETE='1')
                    try: paths[0].read_bytes()
                    except PermissionError: stats['denied']+=1
                    t = Timer(.20,close)
                    t.start()
                elif mode == 'internal':
                    git('push','origin',f'HEAD:refs/heads/push-{i}')
                else:
                    pack = pool.submit(git,'pack-refs','--all',cwd=repo)
                pending = [pool.submit(listing) for _ in range(3)]
                fetch=git('fetch','--prune',check=False)
                if fetch.returncode:
                    stats['fetch-failure']+=1
                else:
                    got=git('for-each-ref','--format=%(objectname) %(refname)','refs/remotes/origin/batch-*').stdout
                    if {r.replace(b'refs/remotes/origin/',b'refs/heads/') for r in got.splitlines()} != expected:
                        stats['fetch-incomplete']+=1
                    else: stats['fetch-ok']+=1
                for task in pending: stats['listing-'+task.result()]+=1
                if mode=='held': t.join()
                elif mode=='external': pack.result()
                end=monotonic()+3
                while paths[0].exists() and monotonic()<end: sleep(.01)
                if paths[0].exists(): stats['skipped-packing']+=1
                else: stats['packed']+=1
        print('RESULT',side,count,mode,dict(stats))
    finally:
        p.stdin.close()
        p.wait(30)

for mode in ['held','internal','external']:
    for count in [20,1000]:
        for side in ['baseline','unlocked','candidate']:
            scenario(side,count,mode,10)
