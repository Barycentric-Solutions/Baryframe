"""Alpine worker. stdin is the script, stdout is the bounded result, status is Bash's.

This file runs only inside the guest. The host supplies two integers, never script text
on the command line. Keep this interface usable from any host language.
"""
import os, resource, select, signal, subprocess, sys, tempfile, time

MiB=1<<20
KEEP=4
PREVIEW=8192

def prune():
    # Only our regular capture files. No shell glob expansion or symlink traversal.
    files=[]
    with os.scandir('/tmp') as entries:
        for entry in entries:
            if entry.name.startswith('fh-out.') and entry.is_file(follow_symlinks=False):
                files.append((entry.stat(follow_symlinks=False).st_mtime_ns,entry.path))
    for _,path in sorted(files,reverse=True)[KEEP:]:
        try:os.unlink(path)
        except FileNotFoundError:pass

def terminate(proc):
    # A shell can trap TERM and exit while another member of its group ignores it.
    try:
        os.killpg(proc.pid,signal.SIGTERM)
        until=time.monotonic()+2
        while time.monotonic()<until:
            proc.poll()
            os.killpg(proc.pid,0)
            time.sleep(.025)
        os.killpg(proc.pid,signal.SIGKILL)
    except ProcessLookupError:pass

def capture(proc,out,limit,cap):
    deadline=time.monotonic()+limit
    size=lines=0
    last=b''
    expired=False
    stream=proc.stdout.fileno()
    while True:
        left=deadline-time.monotonic()
        if left<=0 and not expired and proc.poll() is None:
            expired=True
            terminate(proc)
        # A background process can inherit stdout. Never wait on it after Bash exits.
        done=proc.poll() is not None
        if not select.select([stream],[],[],0 if done else max(0,min(.05,left)))[0]:
            if done:break
            continue
        chunk=os.read(stream,65536)
        if not chunk:break
        out.write(chunk[:max(0,cap-size)])
        size+=len(chunk)
        lines+=chunk.count(b'\n')
        last=chunk[-1:]
        if done and (time.monotonic()>deadline or size>cap):break
    proc.stdout.close()
    try:rc=proc.wait(timeout=max(0,deadline-time.monotonic()))
    except subprocess.TimeoutExpired:
        expired=True
        terminate(proc)
        rc=proc.wait()
    return rc,expired,size,lines+int(bool(last) and last!=b'\n')

def main(limit,file_mb):
    file_limit=file_mb*MiB
    cap=min(16*MiB,file_limit)
    with tempfile.NamedTemporaryFile(dir='/tmp') as script, tempfile.NamedTemporaryFile(dir='/tmp') as out:
        script.write(sys.stdin.buffer.read())
        script.flush()
        resource.setrlimit(resource.RLIMIT_FSIZE,(file_limit,file_limit))
        proc=subprocess.Popen(['/bin/bash',script.name],stdin=subprocess.DEVNULL,stdout=subprocess.PIPE,
                              stderr=subprocess.STDOUT,start_new_session=True)
        rc,expired,size,lines=capture(proc,out,limit,cap)
        kept=out.tell()
        out.seek(0)
        if kept>2*PREVIEW:
            # Publish only finished captures. A running command sees the four previous ones.
            saved='/tmp/fh-out.'+os.path.basename(out.name)
            os.link(out.name,saved)
            label='Full output' if size==kept else 'Saved prefix'
            body=out.read(PREVIEW)+f'\n[{label}: {saved} ({lines} lines, {size} bytes)]\n'.encode()
            out.seek(-PREVIEW,2)
            body+=out.read(PREVIEW)
            prune()
        else:body=out.read()
    notes=[]
    if rc==-signal.SIGTERM:notes.append('Terminated')
    if rc in (-signal.SIGXFSZ,128+signal.SIGXFSZ) or size>cap==file_limit:
        notes.append(f'[shell_file_mb {file_mb} MiB reached]')
    if size>cap:notes.append(f'[Output cut at {cap} bytes.]')
    if expired:notes.append(f'[timeout_s {limit} reached]')
    if notes:
        if body and not body.endswith(b'\n'):body+=b'\n'
        body+=('\n'.join(notes)+'\n').encode()
    code=(128-rc if rc<0 else rc) or (124 if expired else 0)
    sys.stdout.buffer.write(body)
    sys.stdout.buffer.flush()
    sys.stderr.write(f'FH_GUEST_RC={code}\n')
    # Exit status describes Bash; this flag describes the runner's deadline.
    sys.stderr.write(f'FH_GUEST_TIMED_OUT={int(expired)}\n')
    sys.stderr.flush()
    return code

if __name__=='__main__':
    sys.exit(main(int(sys.argv[1]),int(sys.argv[2])))
