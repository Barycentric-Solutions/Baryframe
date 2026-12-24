// Loaded before a Node program that runs on this computer in confinement. Two things that Node does cannot work there, and get a way
// that does. Nothing here gives a program a right it did not have.
'use strict';
const fs = require('fs'), M = require('module'), cp = require('child_process'), net = require('net'), os = require('os'), path = require('path');
const { fileURLToPath, pathToFileURL } = require('url');
const options = process.env.NODE_OPTIONS;

// 1. To follow links Node looks at each folder above a file, and the ones above the project are closed. Windows can say in one step
// where a file really is, so that is asked instead.
const walk = fs.realpathSync, later = fs.realpath;
const closed = e => e && (e.code === 'EPERM' || e.code === 'EACCES');
const real = p => { try { return walk.native(p); } catch { return p; } };
fs.realpathSync = Object.assign((p, o) => { try { return walk(p, o); } catch (e) { if (closed(e)) return walk.native(p, o); throw e; } }, { native: walk.native });
fs.realpath = Object.assign((p, o, done) => {
  if (typeof o === 'function') { done = o; o = undefined; }
  later(p, o, (e, r) => closed(e) ? later.native(p, o, done) : done(e, r));
}, { native: later.native });
const find = M._findPath;
M._findPath = function (...a) { const r = find.apply(this, a); return r ? real(r) : r; };
if (M.registerHooks) M.registerHooks({
  resolve(name, about, next) {
    const r = next(name, about);
    if (typeof r.url === 'string' && r.url.startsWith('file:')) {
      const cut = r.url.search(/[?#]/), url = cut < 0 ? r.url : r.url.slice(0, cut);
      try { r.url = pathToFileURL(real(fileURLToPath(url))).href + (cut < 0 ? '' : r.url.slice(cut)); } catch {}
    }
    return r;
  },
});
if (M.syncBuiltinESMExports) M.syncBuiltinESMExports();

// 2. Windows lets a confined program name its pipes only below LOCAL. The ones that Node makes for a child are elsewhere, and it takes
// the refusal for a name in use and tries the next one, for ever. So a child gets its pipes from here.
let count = 0;
const unique = () => `bf-${process.pid}-${++count}-${Math.random().toString(36).slice(2, 10)}`;
const named = () => '\\\\.\\pipe\\LOCAL\\' + unique();

// A pipe for one stream of a child: an end for this program and one for the child, joined here.
function joined() {
  const ends = [0, 1].map(() => {
    const at = named();
    let got;
    const other = new Promise(r => got = r);
    const server = net.createServer({ allowHalfOpen: true }, s => { server.close(); got(s); });
    server.listen(at).unref();
    return { fd: fs.openSync(at, 'r+'), other };
  });
  Promise.all(ends.map(e => e.other)).then(([a, b]) => {
    for (const [s, o] of [[a, b], [b, a]]) s.unref().on('error', () => {}).on('close', () => o.end()).pipe(o);
  });
  return ends.map(e => e.fd);
}

// The channel of a forked child. Node keeps `shown`; what it asks of it goes to a pipe that may only be there a moment later.
function channel(shown) {
  let pipe, read, over = false;
  const wait = [];
  for (const m of ['readStart', 'readStop', 'ref', 'unref', 'close', 'shutdown', 'writeBuffer', 'writev', 'writeUtf8String', 'writeAsciiString', 'writeLatin1String', 'writeUcs2String'])
    shown[m] = (...a) => pipe ? pipe[m](...a) : over ? 0 : (wait.push([m, a]), 0);
  Object.defineProperties(shown, {
    onread: { get: () => read, set: f => { read = f; } },
    writeQueueSize: { get: () => pipe ? pipe.writeQueueSize : 0 },
  });
  return {
    here(p) { pipe = p; p.onread = b => read && read.call(shown, b); for (const [m, a] of wait) p[m](...a); },
    never() { if (!pipe && !over) { over = true; if (read) read.call(shown); } },
  };
}

const start = cp.ChildProcess.prototype.spawn;
cp.ChildProcess.prototype.spawn = function (about) {
  const child = this, h = this._handle, go = h.spawn;
  h.spawn = function (...all) {
    // One object in older versions, and its parts one by one in newer ones.
    const parts = typeof all[0] === 'string', o = parts ? { envPairs: all[3], stdio: all[4] } : all[0];
    const given = o.stdio, fds = [];
    if (o.envPairs && options && !o.envPairs.some(x => /^NODE_OPTIONS=/i.test(x))) o.envPairs.push('NODE_OPTIONS=' + options);
    o.stdio = given.map(s => {
      if (s.type !== 'pipe' && s.type !== 'overlapped') return s;
      const Pipe = s.handle.constructor;
      if (s.ipc) {
        const at = named(), c = channel(s.handle), server = new Pipe(1);
        const bad = server.bind(at) || server.listen(1);
        if (bad) throw new Error(`Baryframe could not make a channel for a child: ${bad}`);
        server.unref();
        server.onconnection = (no, p) => { server.close(); if (!no) c.here(p); };
        o.envPairs = o.envPairs.filter(x => !x.startsWith('NODE_CHANNEL_FD=')).concat('BF_CHANNEL=' + at);
        child.once('exit', () => setTimeout(c.never, 100));
        return { type: 'ignore' };
      }
      const [mine, its] = joined();
      fds.push(its);
      s.handle = new Pipe(0);
      s.handle.open(mine);
      return { type: 'fd', fd: its };
    });
    if (parts) { all[3] = o.envPairs; all[4] = o.stdio; }
    try { return go.apply(h, all); } finally { o.stdio = given; for (const f of fds) fs.closeSync(f); }
  };
  return start.call(this, about);
};

// While a program waits for a child nothing here runs, so the streams are files then.
try {
  const sync = process.binding('spawn_sync'), run = sync.spawn;
  sync.spawn = function (o) {
    const given = o.stdio, files = [];
    if (o.envPairs && options && !o.envPairs.some(x => /^NODE_OPTIONS=/i.test(x))) o.envPairs.push('NODE_OPTIONS=' + options);
    o.stdio = given.map((s, i) => {
      if (s.type !== 'pipe') return s;
      const at = path.join(os.tmpdir(), unique());
      if (s.readable) fs.writeFileSync(at, s.input || '');
      const fd = fs.openSync(at, s.readable ? 'r' : 'w+');
      files.push({ i, at, fd, out: !s.readable });
      return { type: 'fd', fd };
    });
    try {
      const r = run.call(this, o);
      if (r.output) for (const f of files) if (f.out) r.output[f.i] = fs.readFileSync(f.at);
      return r;
    } finally {
      o.stdio = given;
      for (const f of files) { fs.closeSync(f.fd); try { fs.unlinkSync(f.at); } catch {} }
    }
  };
} catch {}

// And in the child: the channel to the program that forked it.
if (process.env.BF_CHANNEL) {
  const { Pipe, PipeConnectWrap } = process.binding('pipe_wrap');
  const at = process.env.BF_CHANNEL, how = process.env.NODE_CHANNEL_SERIALIZATION_MODE || 'json';
  delete process.env.BF_CHANNEL;
  delete process.env.NODE_CHANNEL_SERIALIZATION_MODE;
  const pipe = new Pipe(0), asked = new PipeConnectWrap(), open = Pipe.prototype.open;
  let c;
  Pipe.prototype.open = function () { c = channel(this); return 0; };
  try { cp._forkChild(-1, how); } finally { Pipe.prototype.open = open; }
  asked.oncomplete = no => { if (no) c.never(); else c.here(pipe); };
  pipe.connect(asked, at);
}
