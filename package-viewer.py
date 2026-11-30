"""Package the viewer, Pyodide and KFX decoder as a single offline Filestash plugin."""
import concurrent.futures, hashlib, io, json, pathlib, sys, urllib.request, zipfile
import base64, tarfile
here=pathlib.Path(__file__).resolve().parent
source=pathlib.Path(sys.argv[1]); output=pathlib.Path(sys.argv[2])
base='https://cdn.jsdelivr.net/pyodide/v0.27.7/full/'
def get(url): return urllib.request.urlopen(url,timeout=80).read()
lock=get(base+'pyodide-lock.json'); pkgs=json.loads(lock)['packages']
files={'pyodide.js':None,'pyodide.asm.js':None,'pyodide.asm.wasm':None,'python_stdlib.zip':None}
def add(name):
    entry=pkgs[name]; files[entry['file_name']]=entry['sha256']
    for dep in entry['depends']: add(dep)
for name in ('lxml','pillow','sqlite3','beautifulsoup4'):add(name)
def retrieve(item):
    name,digest=item;data=get(base+name)
    if digest and hashlib.sha256(data).hexdigest()!=digest: raise ValueError(name)
    return name,data
decoder=io.BytesIO()
with zipfile.ZipFile(decoder,'w',zipfile.ZIP_DEFLATED) as z:
    for p in (source/'engine/kfxlib').rglob('*'):
        if p.is_file() and '__pycache__' not in p.parts:z.write(p,p.relative_to(source/'engine'))
    z.write(source/'engine/nbk_to_pdf.py','nbk_to_pdf.py');z.write(source/'LICENSE','COPYING-scribe-library')
    metadata=json.loads(get('https://pypi.org/pypi/pypdf/5.9.0/json'))
    wheel=next(a for a in metadata['urls'] if a['filename'].endswith('.whl'))
    payload=get(wheel['url']);assert hashlib.sha256(payload).hexdigest()==wheel['digests']['sha256']
    with zipfile.ZipFile(io.BytesIO(payload)) as whl:
        for n in whl.namelist():
            if n.startswith('pypdf/') or 'LICENSE' in n:z.writestr(n,whl.read(n))
with zipfile.ZipFile(output,'w',zipfile.ZIP_DEFLATED,compresslevel=3) as z:
    for p in (here/'viewer').iterdir():z.write(p,p.name)
    pdf_lib=get('https://registry.npmjs.org/pdf-lib/-/pdf-lib-1.17.1.tgz')
    if base64.b64encode(hashlib.sha512(pdf_lib).digest()).decode() != 'V/mpyJAoTsN4cnP31vc0wfNA1+p20evqqnap0KLoRUN0Yk/p3wN52DOEsL4oBFcLdb76hlpKPtzJIgo67j/XLw==':
        raise ValueError('pdf-lib integrity check failed')
    with tarfile.open(fileobj=io.BytesIO(pdf_lib), mode='r:gz') as tar:
        for src,dst in [('dist/pdf-lib.esm.min.js','pdf-lib.js'),('LICENSE.md','LICENSE-pdf-lib.md')]:
            z.writestr(dst,tar.extractfile('package/'+src).read())
    z.writestr('decoder.zip',decoder.getvalue());z.writestr('runtime/pyodide-lock.json',lock)
    with concurrent.futures.ThreadPoolExecutor(6) as pool:
        for name,data in pool.map(retrieve,files.items()):z.writestr('runtime/'+name,data)
