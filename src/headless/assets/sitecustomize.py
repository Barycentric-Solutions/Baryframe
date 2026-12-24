# Loaded by a Python program that runs on this computer in confinement. Two things that Python does cannot work there, and get a way
# that does. Nothing here gives a program a right it did not have.
import os


# A folder made with mode 0o700, as tempfile does, gets permissions of its own on Windows: the owner's and nobody else's, which shuts
# out the very program that made it. It gets the usual ones here.
def _folder(make):
    def mkdir(path, mode=0o777, *, dir_fd=None):
        return make(path, 0o777 if mode == 0o700 else mode, dir_fd=dir_fd)
    return mkdir


# Windows lets a confined program name its pipes only below LOCAL. multiprocessing and asyncio name theirs elsewhere.
def _pipe(use):
    def call(name, *rest):
        top = '\\\\.\\pipe\\'
        if isinstance(name, str) and name.lower().startswith(top) and not name.lower().startswith(top + 'local\\'):
            name = top + 'LOCAL\\' + name[len(top):]
        return use(name, *rest)
    return call


os.mkdir = _folder(os.mkdir)
try:
    import _winapi
    for _n in ('CreateNamedPipe', 'CreateFile', 'WaitNamedPipe'):
        setattr(_winapi, _n, _pipe(getattr(_winapi, _n)))
except ImportError:
    pass
