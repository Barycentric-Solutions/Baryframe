from pathlib import Path
import os,sys,hashlib,subprocess,zipfile,shutil
root=Path(__file__).resolve().parent
def digest(p):
 with p.open('rb') as f:return hashlib.file_digest(f,'sha256').hexdigest()
def main(folder,output):
 folder=folder.resolve(); output=output.resolve()
 assert folder.is_dir() and output.parent.is_dir() and not output.exists()
 manifest=folder/'SHA256SUMS.txt'
 files=sorted(f for f in folder.rglob('*') if f.is_file() and f!=manifest)
 pins={n:h for h,n in (l.split('  ',1) for l in (folder/'docs/runtime-pins.sha256').read_text().splitlines())}
 assert len(pins)==12 and {f.relative_to(folder/'runtime').as_posix() for f in (folder/'runtime').rglob('*') if f.is_file()}==set(pins)
 assert all(digest(folder/'runtime'/n)==h for n,h in pins.items())
 for f in files:
  assert not f.is_symlink() and not f.is_junction()
  n=f.relative_to(folder).as_posix()
  assert n in {'baryframe.exe','baryframe-cli.exe','README.md','README-CLI.md','LICENSE.txt','RELEASE-STATUS.txt','RUST-DEPENDENCIES.csv','THIRD-PARTY-NOTICES.txt'} or n.startswith(('docs/','LICENSES/')) or (n.startswith('runtime/') and n.removeprefix('runtime/') in pins)
  assert n.endswith('.exe') == (n in {'baryframe.exe','baryframe-cli.exe','runtime/qemu-system-x86_64.exe'})
 manifest.write_text(''.join(f'{digest(f)}  {f.relative_to(folder).as_posix()}\n' for f in files),encoding='ascii')
 stage=output.parent/'build-staging';stage.mkdir(exist_ok=False)
 zpath=stage/'payload.zip'
 with zipfile.ZipFile(zpath,'x',zipfile.ZIP_DEFLATED,compresslevel=3) as z:
  for f in files+[manifest]:
   i=zipfile.ZipInfo(f.relative_to(folder).as_posix(),(2026,12,23,0,0,0));i.compress_type=zipfile.ZIP_DEFLATED;i.create_system=0;i.external_attr=0x20
   i._compresslevel=3
   with f.open('rb') as src,z.open(i,'w') as dst:shutil.copyfileobj(src,dst,1024*1024)
 with zipfile.ZipFile(zpath) as z:
  assert z.testzip() is None
  for n in z.namelist():
   with z.open(n) as v: assert hashlib.file_digest(v,'sha256').hexdigest()==digest(folder/n)
 s=(root/'Setup.cs').read_text(encoding='utf8')
 for key,val in {'RELEASE':folder.name,'PAYLOAD_HASH':digest(zpath),'PAYLOAD_LENGTH':str(zpath.stat().st_size),'MANIFEST_HASH':digest(manifest),'RUNTIME_PINS_HASH':digest(folder/'docs/runtime-pins.sha256')}.items():
  assert '@'+key+'@' in s;s=s.replace('@'+key+'@',val)
 (stage/'Setup.cs').write_text(s,encoding='utf8')
 compiler=Path(os.environ['SystemRoot'])/'Microsoft.NET/Framework64/v4.0.30319/csc.exe'
 stub=stage/'setup-stub.exe'
 subprocess.run([str(compiler),'/nologo','/target:winexe','/platform:x64','/optimize+','/reference:System.IO.Compression.dll','/reference:System.IO.Compression.FileSystem.dll','/reference:System.Windows.Forms.dll','/reference:System.Web.Extensions.dll','/out:'+str(stub),str(stage/'Setup.cs')],check=True)
 with output.open('xb') as f,stub.open('rb') as a,zpath.open('rb') as z:shutil.copyfileobj(a,f);shutil.copyfileobj(z,f)
 with output.open('rb') as f:
  f.seek(-zpath.stat().st_size,2);assert digest(zpath)==hashlib.file_digest(f,'sha256').hexdigest()
 (output.parent/(output.name+'.sha256')).write_text(digest(output)+'  '+output.name+'\n',encoding='ascii')
 print('installer',digest(output),output.stat().st_size,'payload',digest(zpath),zpath.stat().st_size,'manifest',digest(manifest),len(files)+1)
if __name__=='__main__':main(Path(sys.argv[1]),Path(sys.argv[2]))
