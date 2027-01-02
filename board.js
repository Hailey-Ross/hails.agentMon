// agentMon: renders the hive. Two inputs pushed by the app: the slow scan (every minute: projects, git, PRs,
// titles) and live snapshots (open sessions, the work under them, the kitten, the build gate). Views: #home,
// #sessions, #projects[/name], #prs, #queue. The page is patched in place; view switches cross-fade.
(function () {
  'use strict';
  const $ = (id) => document.getElementById(id);
  const view = $('view');
  const app = !!window.AGENTMON_APP && !!(window.ipc && window.ipc.postMessage);
  const post = (m) => { if (app) window.ipc.postMessage(m); else if (window.AGENTMON_WEB) window.AGENTMON_WEB(m); };
  let slow = null, slowStamp = '', live = null, shownView = '';

  // ---------- helpers ----------
  const esc = (s) => String(s == null ? '' : s).replace(/[&<>"']/g, (c) => ({ '&': '&amp;', '<': '&lt;', '>': '&gt;', '"': '&quot;', "'": '&#39;' }[c]));
  const ms = (iso) => (iso ? Date.now() - new Date(iso).getTime() : Infinity);
  function ago(iso) {
    const s = ms(iso) / 1000;
    if (!isFinite(s)) return '';
    if (s < 45) return 'just now';
    if (s < 3600) return Math.round(s / 60) + ' min ago';
    if (s < 86400) return Math.round(s / 3600) + ' h ago';
    return Math.round(s / 86400) + ' d ago';
  }
  function dur(iso) {
    const m = Math.max(0, Math.round(ms(iso) / 60000));
    return m < 1 ? 'just started' : m < 60 ? m + ' min' : Math.floor(m / 60) + ' h ' + (m % 60) + ' min';
  }
  // Warm hues only (honey, amber, rose, leaf, sky) so every project still reads as part of the hive.
  const HUES = [38, 18, 52, 345, 95, 200, 28, 8, 140, 265];
  function hue(name) { let h = 0; for (const c of name) h = (h * 31 + c.charCodeAt(0)) >>> 0; return HUES[h % HUES.length]; }
  function initials(name) {
    const w = name.replace(/^hails[.\-]?/i, '').split(/[\s._-]+/).filter(Boolean);
    const p = w.length ? w : [name];
    return ((p[0][0] || '') + (p[1] ? p[1][0] : (p[0][1] || ''))).toUpperCase();
  }
  const av = (name, size) => `<span class="av ${size || ''}" style="--h:${hue(name)}" aria-hidden="true">${esc(initials(name))}</span>`;
  const tag = (cls, text) => `<span class="tag ${cls}"><i></i>${esc(text)}</span>`;
  const sessName = (s) => s.name || s.title || s.aiTitle || String(s.id || 'session').slice(0, 8);
  const projHref = (p) => '#projects/' + encodeURIComponent(p.name);
  function tokens(s) { return String(s || '').toLowerCase().split(/[\s._\-\/\\]+/).filter((t) => t.length >= 3); }

  // ---------- individuality: every bee and cell gets its own stable traits ----------
  function seedOf(str) { let h = 2166136261; for (const c of String(str)) { h ^= c.charCodeAt(0); h = Math.imul(h, 16777619); } return h >>> 0; }
  function rng(seed) { let s = seed || 1; return () => { s ^= s << 13; s ^= s >>> 17; s ^= s << 5; return ((s >>> 0) % 1000003) / 1000003; }; }
  const BODIES = ['#f5b83d', '#efa21d', '#ffd24a', '#e8952a', '#ffcf6b', '#d98a14', '#f7c14f'];
  const traitCache = new Map();
  function traits(id, keep = true) {
    let t = traitCache.get(id);
    if (t) return t;
    const r = rng(seedOf(id));
    t = {
      scale: 0.8 + r() * 0.4, body: BODIES[Math.floor(r() * BODIES.length)], stripes: r() < 0.35 ? 3 : 2, stripeW: 2.1 + r() * 1.4,
      plump: 0.88 + r() * 0.3, head: 3.3 + r() * 1.5, wing: 0.78 + r() * 0.5, wingTilt: r() * 16 - 8, antenna: r() * 8 - 4,
      flapA: 0.055 + r() * 0.07, flapB: 0.055 + r() * 0.07, buzz: 2.1 + r() * 3.4, buzzKind: Math.floor(r() * 4), buzzDelay: -r() * 6,
      jitter: 0.22 + r() * 0.3, tilt: r() * 26 - 13, build: 11 + r() * 17, buildKind: Math.floor(r() * 3), buildDelay: -r() * 20,
      fill: 7 + r() * 11, fillDelay: -r() * 30, fillKind: Math.floor(r() * 3), wave: 1.4 + r() * 2.6, waveBack: r() < 0.4, wobble: 1.6 + r() * 1.6, seed: seedOf(id), fx1: 0.6 + r() * 1.2, fx2: 1.4 + r() * 1.6, fy1: 0.7 + r() * 1.3, fy2: 1.6 + r() * 1.9, slosh1: 0.5 + r() * 0.9, slosh2: 1.1 + r() * 1.3, waveSpeed: 1.2 + r() * 2.4, buildA: 0.12 + r() * 0.25, buildB: 0.31 + r() * 0.4,
    };
    if (keep) traitCache.set(id, t);
    return t;
  }
  const f2 = (n) => n.toFixed(2);
  // One bee drawn from its traits (centered on 0,0, about 24 units long before scaling).
  function beeInner(t) {
    const rx = 9 * t.plump, ry = 6;
    let stripes = '';
    const xs = t.stripes === 3 ? [-4.6, -0.8, 3] : [-3.6, 1.4];
    for (const x of xs) stripes += `<path d="M${x} ${-ry + 0.6}v${(ry - 0.6) * 2}" stroke="#2b1a00" stroke-width="${f2(t.stripeW)}"/>`;
    const w = t.wing;
    return `<g transform="rotate(${f2(t.tilt)}) scale(${f2(t.scale)})">
      <ellipse class="wing" cx="-2" cy="${f2(-5.5 * w)}" rx="${f2(4 * w)}" ry="${f2(6 * w)}" transform="rotate(${f2(-8 + t.wingTilt)} -2 ${f2(-5.5 * w)})" style="animation-duration:${f2(t.flapA)}s"/>
      <ellipse class="wing" cx="3" cy="${f2(-5.8 * w)}" rx="${f2(3.8 * w)}" ry="${f2(5.6 * w)}" transform="rotate(${f2(10 + t.wingTilt)} 3 ${f2(-5.8 * w)})" style="animation-duration:${f2(t.flapB)}s;animation-delay:-${f2(t.flapA / 2)}s"/>
      <ellipse cx="0" cy="1" rx="${f2(rx)}" ry="${ry}" fill="${t.body}" stroke="#2b1a00" stroke-width="1"/>
      <g clip-path="none">${stripes}</g>
      <circle cx="${f2(rx + t.head * 0.55)}" cy="0" r="${f2(t.head)}" fill="#2b1a00"/>
      <circle cx="${f2(rx + t.head * 0.9)}" cy="-1" r="0.9" fill="#fff"/>
      <path d="M${f2(rx + t.head * 0.4)} ${f2(-t.head * 0.8)}q2 -4 ${f2(4 + t.antenna * 0.4)} ${f2(-4.5 + t.antenna * 0.3)}" fill="none" stroke="#2b1a00" stroke-width="1" stroke-linecap="round"/>
      <path d="M${f2(-rx)} 1l-3 0.6" stroke="#2b1a00" stroke-width="1.4" stroke-linecap="round"/></g>`;
  }
  const miniBee = (id) => `<svg class="mini-bee" viewBox="-14 -13 30 24" aria-hidden="true">${beeInner(traits(id))}</svg>`;

  // ---------- session state ----------
  // busy: thinking; shell: running a command; idle + child processes: background work;
  // waiting: asking you something (permission or a question); idle: done, waiting on your reply.
  function sstate(s) {
    if (!s.running) return { key: 'closed', tone: '', label: 'closed' };
    const t = s.tasks || [];
    if (s.status === 'waiting') return { key: 'asks', tone: 'bad', label: 'needs your answer' };
    if (s.queued) return { key: 'busy', tone: 'warn', label: `waiting for a build slot (${ordinal(s.queued)} in line)` };
    if (s.pausedJob) return { key: 'busy', tone: 'warn', label: 'build paused, machine full' };
    if (s.status === 'busy') return { key: 'busy', tone: 'busy', label: 'working' };
    if (s.status === 'shell') return { key: 'busy', tone: 'busy', label: t.length ? 'running ' + t[t.length - 1].label : 'running a command' };
    if (t.length) return { key: 'busy', tone: 'busy', label: 'background: ' + t[t.length - 1].label };
    if (s.status === 'idle') return { key: 'ready', tone: 'ready', label: 'ready for you' };
    return { key: 'ready', tone: 'ready', label: s.status || 'open' };
  }
  const jobsAsking = (st) => st.needs.filter((n) => String(n.key).startsWith('job'));
  function kittenTone(mood, text) {
    // "Question: ..." = an agent waiting on your answer.
    if (/question|ask/i.test(mood || '') || /^Question\b/i.test(text || '')) return 'question';
    if (/fail|problem|error|worried/i.test(mood || '')) return 'problem';
    if (/wait/i.test(mood || '')) return 'waiting';
    if (mood) return 'work';
    return /^(Failed|Error|Problem|Blocked)\b/.test(text) ? 'problem' : /^Waiting\b/.test(text) ? 'waiting' : 'work';
  }

  // ---------- live merge: the slow data plus the latest live snapshot ----------
  const askedFor = new Set();
  const norm = (p) => String(p || '').toLowerCase().replace(/\//g, '\\').replace(/\\+$/, '');
  function merged() {
    if (!slow) return null;
    const d = structuredClone(slow);
    if (!live) return d;
    const L = live.data, t = live.t;
    const owners = [];
    for (const p of d.projects) {
      owners.push([norm(p.root), p]);
      for (const w of (p.git ? p.git.worktrees : [])) owners.push([norm(w.path), p]);
    }
    owners.sort((a, b) => b[0].length - a[0].length);
    const find = (cwd) => { const c = norm(cwd); for (const [r, p] of owners) if (c === r || c.startsWith(r + '\\')) return p; return null; };
    const liveIds = new Set(L.sessions.map((s) => s.id));
    for (const p of d.projects) for (const s of p.sessions) if (s.running && !liveIds.has(s.id)) { s.running = false; s.status = ''; s.tasks = []; }
    for (const ls of L.sessions) {
      const p = find(ls.cwd);
      if (!p) { if (!askedFor.has(ls.id)) { askedFor.add(ls.id); post('refresh'); } continue; }
      let s = p.sessions.find((x) => x.id === ls.id);
      const labels = new Map(((s && s.tasks) || []).map((x) => [x.pid, x.label]));
      const tasks = (ls.tasks || []).map((x) => ({ pid: x.pid, label: x.label || labels.get(x.pid) || x.exe, started: x.started ? new Date(x.started).toISOString() : null, cpuAt: x.cpuAt || null }));
      if (!s) {
        s = { id: ls.id, name: '', title: '', aiTitle: '', where: '', lastWrite: new Date(ls.since || t).toISOString(), lastPrompt: '', lastSaid: '' };
        p.sessions.unshift(s);
      }
      Object.assign(s, { running: true, status: ls.status || '', name: ls.name || s.name, pid: ls.pid, tasks, since: ls.since || null, activity: ls.activity || null, subagents: ls.subagents || [] });
      if (norm(ls.cwd) !== norm(p.root)) s.where = String(ls.cwd).split(/[\\/]/).pop();
    }
    if (Array.isArray(L.kitten)) {
      d.kitten = L.kitten.map((k) => ({
        name: k.session || '', text: k.text, time: new Date(t - (k.age_secs || 0) * 1000).toISOString(), mood: kittenTone(k.mood, k.text),
        kind: k.mood || '', progress: k.progress == null ? null : k.progress, progressLabel: k.progress_label || '', project: '',
      }));
    }
    d.gate = L.gate || null;
    d.codex = L.codex || null;
    d.agents = L.agents || [];
    d.jobs = L.jobs || [];
    d.questions = L.questions || [];
    return d;
  }
  function ordinal(n) { const s = ['th', 'st', 'nd', 'rd'], v = n % 100; return n + (s[(v - 20) % 10] || s[v] || s[0]); }

  // ---------- derived ----------
  function kittenProject(k, projects) {
    if (k.project) return projects.find((p) => p.name === k.project) || null;
    if (!k.name) return null;
    const kt = tokens(k.name);
    for (const p of projects) {
      if (p.sessions.some((s) => s.name && s.name.toLowerCase() === k.name.toLowerCase())) return p;
      const leaves = (p.git ? p.git.worktrees : []).map((w) => w.leaf.toLowerCase());
      if (kt.some((t) => leaves.includes(t))) return p;
      const pt = tokens(p.name).filter((t) => t !== 'hails');
      if (kt.some((k2) => k2.length >= 4 && !GENERIC.has(k2) && pt.some((t) => t.startsWith(k2)))) return p;
    }
    return null;
  }
  function derive(d) {
    const projects = d.projects.slice();
    const sessions = [];
    // The build gate: who is queued (and where), whose build agentMon paused.
    const gate = d.gate || null;
    const queuedAt = new Map(), pausedFor = new Map();
    if (gate) {
      gate.waiting.forEach((w, i) => { if (w.sid && !queuedAt.has(w.sid)) queuedAt.set(w.sid, i + 1); });
      for (const j of gate.jobs) if (j.paused && j.sid) pausedFor.set(j.sid, j);
    }
    for (const p of projects) for (const s of p.sessions) {
      const x = Object.assign({ project: p }, s);
      x.queued = s.running ? queuedAt.get(s.id) || 0 : 0;
      x.pausedJob = s.running ? pausedFor.get(s.id) || null : null;
      x.st = sstate(x);
      sessions.push(x);
    }
    const running = sessions.filter((s) => s.running);
    const by = (k) => running.filter((s) => s.st.key === k);
    const kitten = d.kitten.map((k) => Object.assign({ proj: kittenProject(k, projects) }, k));
    const needs = [];
    for (const k of kitten) if (k.mood !== 'work') needs.push({ tone: k.mood === 'problem' ? 'bad' : 'warn', title: k.text, sub: (k.mood === 'question' ? 'Asking you · ' : 'Kitten') + (k.name ? (k.mood === 'question' ? '' : ': ') + k.name : ''), when: k.time, proj: k.proj, key: 'k' + k.name + k.text });
    // Background jobs that are blocked on you.
    for (const j of d.jobs || []) if (j.needs) needs.push({ tone: 'warn', title: `Job needs you: ${j.needs}`, sub: j.detail || j.state, when: j.updated, key: 'job' + j.id });
    for (const p of projects) {
      for (const pr of p.prs) if (pr.checks === 'fail') needs.push({ tone: 'bad', title: `#${pr.number} checks failing`, sub: pr.title, url: pr.url, proj: p, key: 'pr' + pr.url });
      for (const r of p.runs) if (r.result === 'fail') needs.push({ tone: 'bad', title: `CI ${r.state}: ${r.workflow}`, sub: `${r.repo} on ${r.branch}`, url: r.url, when: r.created, proj: p, key: 'run' + r.url });
      if (p.git && p.git.behind) needs.push({ tone: 'warn', title: `${p.git.behind} commits behind ${p.git.upstream}`, sub: 'Pull before you start', proj: p, key: 'behind' + p.name });
    }
    for (const p of projects) {
      const mine = running.filter((s) => s.project === p);
      p._busy = mine.filter((s) => s.st.key === 'busy').length;
      p._asks = mine.filter((s) => s.st.key === 'asks').length;
      p._open = mine.length;
      p._dirty = p.git ? p.git.changed + p.git.worktrees.reduce((a, w) => a + w.changed, 0) : 0;
    }
    projects.sort((a, b) => b._asks - a._asks || b._busy - a._busy || b._open - a._open || ms(a.lastActive) - ms(b.lastActive));
    return { projects, sessions, running, busy: by('busy'), ready: by('ready'), asks: by('asks'), kitten, needs, gate, codex: d.codex || null, agents: d.agents || [], jobs: d.jobs || [], questions: d.questions || [] };
  }
  const kittenFor = (st, p) => st.kitten.filter((k) => k.proj === p);
  // The kitten line of one session: the line whose name shares a word with the session's name or worktree
  // (project words and generic words do not count). Without such a word, only a project with one working
  // session and one line gets that line; otherwise it stays on the project.
  const GENERIC = new Set(['agent', 'desktop', 'alpha', 'session', 'claude', 'main']);
  function sessionKitten(st, s) {
    const ks = kittenFor(st, s.project);
    if (!ks.length) return null;
    const own = new Set(tokens(s.project.name));
    const words = tokens([sessName(s), s.where || ''].join(' ')).filter((t) => t.length >= 4 && !own.has(t) && !GENERIC.has(t));
    const hit = ks.find((k) => tokens(k.name).filter((t) => !own.has(t)).some((t) => words.some((w) => t.startsWith(w) || (w.startsWith(t) && t.length >= 4))));
    if (hit) return hit;
    const busyHere = st.busy.filter((x) => x.project === s.project);
    return busyHere.length === 1 && ks.length === 1 ? ks[0] : null;
  }
  // The kitten's own progress, with an ETA from its pace so far (the time since this text went up).
  function kbar(k) {
    if (k.progress == null) return '';
    let eta = '';
    const el = (Date.now() - Date.parse(k.time)) / 1000;
    if (k.progress > 0.03 && k.progress < 0.98 && el > 20) eta = ' · about ' + fmt(el * (1 - k.progress) / k.progress) + ' left';
    return `<div class="kbar"><div class="meter"><span style="width:${(k.progress * 100).toFixed(1)}%"></span></div><span>${esc((k.progressLabel || Math.round(k.progress * 100) + '%') + eta)}</span></div>`;
  }

  // ---------- transitions: what just changed ----------
  const lastKey = new Map();        // session id -> state key at the last render
  const justUntil = new Map();      // session id -> time its "just changed" glow ends
  let nextExpiry = 0;
  function noteTransitions(st) {
    const now = Date.now();
    for (const s of st.running) {
      const prev = lastKey.get(s.id);
      if (prev && prev !== s.st.key) {
        justUntil.set(s.id, now + 4200);
        if ((s.st.key === 'ready' || s.st.key === 'asks') && prev === 'busy' && !document.hasFocus()) post('attention');
      }
      lastKey.set(s.id, s.st.key);
    }
    for (const id of [...lastKey.keys()]) if (!st.running.some((s) => s.id === id)) lastKey.delete(id);
    for (const [id, t] of justUntil) if (t < now) justUntil.delete(id);
    nextExpiry = Math.min(...[...justUntil.values()], Infinity);
  }
  const isJust = (id) => (justUntil.get(id) || 0) > Date.now();

  // ---------- time: how long things usually take, and whether something looks stuck ----------
  // History (kept in the widget's own storage): the durations of finished tasks per project + task, and of
  // finished working turns per project; the last 12 of each. Typical = the median; slow = the 80th percentile.
  const TIMES_KEY = 'am-times-v1';
  let times;
  try { times = JSON.parse(localStorage.getItem(TIMES_KEY)); } catch (e) { times = null; }
  if (!times || !times.task) times = { task: {}, turn: {}, open: {}, turnStart: {} };
  if (!times.gate) times.gate = {};
  if (!times.gateOpen) times.gateOpen = {};
  // A gated command's history key: who (the gate session name) and its first two plain words.
  const gateKey = (x) => String(x.session || '').toLowerCase() + '|' +
    String(x.cmd || '').split(/\s+/).filter((w) => w && !w.startsWith('-') && !/[\\/:]/.test(w) && !/^\d/.test(w)).slice(0, 2).join(' ').toLowerCase();
  function fmt(sec) {
    sec = Math.max(0, Math.round(sec));
    if (sec < 60) return sec + ' s';
    const m = Math.round(sec / 60);
    return m < 60 ? m + ' min' : Math.floor(m / 60) + ' h ' + (m % 60) + ' min';
  }
  const taskKey = (p, label) => p + '|' + String(label || '').toLowerCase();
  function pushTime(map, key, v) { const l = map[key] || (map[key] = []); l.push(Math.round(v)); while (l.length > 12) l.shift(); }
  function typical(list) {
    if (!list || list.length < 2) return null;
    const a = list.slice().sort((x, y) => x - y);
    const q = (f) => a[Math.min(a.length - 1, Math.floor(f * (a.length - 1) + 0.5))];
    return { median: q(0.5), slow: q(0.8), n: a.length };
  }
  const isWorking = (s) => s.st.key === 'busy';
  function recordTimes(st) {
    const now = Date.now();
    let changed = false;
    const seen = new Set();
    for (const s of st.running) for (const t of s.tasks || []) {
      if (!t.started) continue;
      const id = s.project.name + '|' + t.pid;
      seen.add(id);
      const key = taskKey(s.project.name, t.label);
      if (!times.open[id]) { times.open[id] = { key, started: Date.parse(t.started) }; changed = true; }
      else if (times.open[id].key !== key) { times.open[id].key = key; changed = true; }
    }
    for (const [id, o] of Object.entries(times.open)) {
      if (seen.has(id)) continue;
      const secs = (now - o.started) / 1000;
      if (secs > 5 && secs < 6 * 3600) pushTime(times.task, o.key, secs);
      delete times.open[id];
      changed = true;
    }
    for (const s of st.running) {
      const start = times.turnStart[s.id];
      if (isWorking(s) && !start) { times.turnStart[s.id] = s.since && s.status !== 'idle' ? s.since : now; changed = true; }
      // Claude's own status-change time is exact; an earlier one replaces a guess made before it arrived.
      else if (isWorking(s) && s.since && s.status !== 'idle' && s.since < start) { times.turnStart[s.id] = s.since; changed = true; }
      else if (!isWorking(s) && start) {
        const secs = (now - start) / 1000;
        if (secs > 20 && secs < 12 * 3600) pushTime(times.turn, s.project.name, secs);
        delete times.turnStart[s.id];
        changed = true;
      }
    }
    for (const id of Object.keys(times.turnStart)) if (!st.running.some((s) => s.id === id)) { delete times.turnStart[id]; changed = true; }
    // How long each command run through the gate takes (holds excluded: their length is the agent's choice).
    if (st.gate) {
      const live = new Set();
      for (const j of st.gate.jobs) {
        if (!j.gated || j.kind === 'hold' || !j.started) continue;
        live.add(String(j.pid));
        if (!times.gateOpen[j.pid]) { times.gateOpen[j.pid] = { key: gateKey(j), started: j.started }; changed = true; }
      }
      for (const [pid, o] of Object.entries(times.gateOpen)) {
        if (live.has(pid)) continue;
        const secs = (now - o.started) / 1000;
        if (secs > 3 && secs < 6 * 3600) pushTime(times.gate, o.key, secs);
        delete times.gateOpen[pid];
        changed = true;
      }
    }
    if (changed) try { localStorage.setItem(TIMES_KEY, JSON.stringify(times)); } catch (e) { /* storage full or off */ }
  }
  // An estimate from the usual time, while there is one. Past it, a long job is just a long job: no judgment,
  // only the time it has run (the honey stays where it got to).
  function verdict(elapsed, typ) {
    if (!typ) return { kind: 'new', text: '', frac: null };
    const m = typ.median;
    if (elapsed < m) return { kind: 'on', text: `about ${fmt(m - elapsed)} left`, frac: elapsed / m };
    return { kind: 'over', text: '', frac: 1 };
  }
  // Timing and health of every open session: turn time, each task's time against its history, and
  // signs of being stuck (a task using no CPU for minutes, or a working session writing nothing at all).
  const stuckSeen = new Set();
  // Tools that should be using CPU while they run (so a long stretch without any means trouble).
  const COMPUTE = new Set(['cargo', 'rustc', 'msbuild', 'cmake', 'ninja', 'cl', 'link', 'dotnet', 'devenv', 'gradle', 'go', 'make', 'mingw32-make',
    'clang', 'clang++', 'gcc', 'g++', 'javac', 'mvn', 'npm', 'pnpm', 'yarn', 'bun', 'deno', 'tsc', 'webpack', 'vite', 'pytest', 'cargo-nextest']);
  const isCompute = (t) => COMPUTE.has(String(t.label || '').split(/\s+/)[0].toLowerCase().replace(/\.exe$/, ''));
  function annotate(st) {
    const now = Date.now();
    for (const s of st.running) {
      const since = s.since || null;
      s.waitFor = !isWorking(s) && since ? (now - since) / 1000 : null;
      const start = times.turnStart[s.id];
      s.turnSecs = isWorking(s) && start ? (now - start) / 1000 : null;
      s.turnV = s.turnSecs != null ? verdict(s.turnSecs, typical(times.turn[s.project.name])) : null;
      for (const t of s.tasks || []) {
        t.secs = t.started ? (now - Date.parse(t.started)) / 1000 : null;
        t.v = t.secs != null ? verdict(t.secs, typical(times.task[taskKey(s.project.name, t.label)])) : null;
        t.quiet = t.cpuAt ? (now - t.cpuAt) / 1000 : null;
      }
      s.health = null;
      // "No CPU for minutes" only means hung for a compute tool (a build, a compiler, a test runner). A watcher
      // (gh run watch, a sleep, a remote wait) is supposed to sit still, and running one is a deliberate wait,
      // as is a kitten line in the waiting mood.
      const tasks = s.tasks || [];
      const hung = tasks.find((t) => !t.paused && isCompute(t) && t.quiet != null && t.quiet > 300 && t.secs > 360);
      const activeTask = tasks.some((t) => t.quiet != null && t.quiet < 120);
      const waitingOnPurpose = !!(s.queued || s.pausedJob) || tasks.some((t) => !isCompute(t)) || st.kitten.some((k) => k.mood === 'waiting' && sessionKitten(st, s) === k);
      const silent = s.activity ? (now - s.activity) / 1000 : null;
      // Waiting in the build queue (or paused by it) is never stuck, however long the turn has run.
      if (s.queued || s.pausedJob) s.health = { level: 'warn', stuck: false, why: s.queued ? 'waiting its turn in the build queue' : 'its build is paused until there is room' };
      else if (hung) s.health = { level: 'bad', stuck: true, why: `${hung.label} has used no CPU for ${fmt(hung.quiet)}` };
      else if (s.status === 'busy' && silent != null && silent > 600 && !activeTask && !waitingOnPurpose) s.health = { level: 'bad', stuck: true, why: `nothing written for ${fmt(silent)}` };
      // How long something runs is never a health signal (long jobs are just long); only signs of life are.
      else if (s.status === 'busy' && silent != null && silent > 300 && !activeTask && !waitingOnPurpose) s.health = { level: 'warn', stuck: false, why: `quiet for ${fmt(silent)}` };
      else if (s.st.key === 'asks' && s.waitFor > 600) s.health = { level: 'warn', stuck: false, why: `has been asking you for ${fmt(s.waitFor)}` };
    }
    for (const s of st.running) {
      if (s.health && s.health.stuck) {
        st.needs.unshift({ tone: s.health.level, title: `${sessName(s)} looks stuck`, sub: s.health.why, proj: s.project, key: 'stuck' + s.id, pid: s.pid });
        if (!stuckSeen.has(s.id)) { stuckSeen.add(s.id); if (!document.hasFocus()) post('attention'); }
      } else stuckSeen.delete(s.id);
    }
  }
  const etaBar = (v, label) => (v && v.kind === 'over' ? `<div class="eta over"><span>${esc(label)}</span></div>` : v && v.frac != null
    ? `<div class="eta ${v.kind}"><div class="meter"><span style="width:${Math.min(100, v.frac * 100).toFixed(0)}%"></span></div><span>${esc(label)}${v.text ? ' · ' + esc(v.text) : ''}</span></div>`
    : '');

  // ---------- the hive: cells that sessions build, finish, and leave behind ----------
  const HW = 1400, HH = 230, R = 46, CX = 1270, CY = 100;
  const hexXY = (q, r) => [CX + R * 1.5 * q, CY + R * Math.sqrt(3) * (r + q / 2)];
  const hexPath = (x, y, rr) => { let d = ''; for (let i = 0; i < 6; i++) { const a = Math.PI / 3 * i; d += (i ? 'L' : 'M') + (x + rr * Math.cos(a)).toFixed(1) + ' ' + (y + rr * Math.sin(a)).toFixed(1); } return d + 'Z'; };
  // The places cells can take; a hive zoomed out to fit Codex cells (fitHive) has more rows below.
  const slotsAt = (zoom) => {
    const out = [];
    for (let q = -9; q <= 2; q++) for (let r = -5; r <= 8; r++) {
      const [x, y] = hexXY(q, r);
      if (x >= 820 && x <= 1340 && y >= 50 && y <= 190 + HH / zoom - HH) out.push(q + ',' + r);
    }
    return out;
  };
  let SLOTS = slotsAt(1);
  const slotXY = (k) => { const [q, r] = k.split(',').map(Number); return hexXY(q, r); };
  // Cells only go where they are seen and clear of the greeting: the right part of what the banner shows
  // (layoutHive moves this line when the widget is resized).
  let slotMinX = 820;
  const inView = (k) => slotXY(k)[0] >= slotMinX && SLOTS.includes(k);
  const DIRS = [[1, 0], [1, -1], [0, -1], [-1, 0], [-1, 1], [0, 1]];
  const HIVE_KEY = 'am-hive-v1';
  let hive;
  try { hive = JSON.parse(localStorage.getItem(HIVE_KEY)) || null; } catch (e) { hive = null; }
  if (!hive || !hive.cells) hive = { cells: {}, owner: {}, last: {} };
  for (const k of Object.keys(hive.cells)) if (!SLOTS.includes(k)) delete hive.cells[k];
  const moves = [];                 // flights to animate after the next render: { id, from, to }
  const arrive = new Map();         // session id -> time its bee lands in a new cell
  function freeSlot(near, salt) {
    const used = new Set(Object.keys(hive.cells));
    if (near) {
      const [q, r] = near.split(',').map(Number);
      const r2 = rng(salt);
      const dirs = DIRS.slice().sort(() => r2() - 0.5);
      for (const [dq, dr] of dirs) { const k = (q + dq) + ',' + (r + dr); if (SLOTS.includes(k) && inView(k) && !used.has(k)) return k; }
    }
    const [nx, ny] = near ? slotXY(near) : [CX, CY];
    const free = SLOTS.filter((k) => inView(k) && !used.has(k)).sort((a, b) => { const [ax, ay] = slotXY(a), [bx, by] = slotXY(b); return Math.hypot(ax - nx, ay - ny) - Math.hypot(bx - nx, by - ny); });
    if (free.length) return free[0];
    // Full: the oldest finished cell makes room.
    const capped = Object.entries(hive.cells).filter(([, c]) => !c.sid).sort((a, b) => a[1].at - b[1].at);
    if (capped.length) { delete hive.cells[capped[0][0]]; return capped[0][0]; }
    return null;
  }
  function syncHive(st) {
    const now = Date.now(), jobs = codexJobs(st);
    map.need = jobs.length ? st.running.length + jobs.length : 0;
    fitHive();
    let changed = false;
    // Out of view after a resize: finished cells there are cleared; a live session's cell moves into view.
    for (const [k, c] of Object.entries(hive.cells)) {
      if (inView(k)) continue;
      delete hive.cells[k];
      if (c.sid && hive.owner[c.sid] === k) delete hive.owner[c.sid];
      changed = true;
    }
    for (const s of st.running) {
      const key = s.st.key, prev = hive.last[s.id];
      let cell = hive.owner[s.id];
      if (!cell || !hive.cells[cell] || hive.cells[cell].sid !== s.id) {
        cell = freeSlot(null, seedOf(s.id));
        if (!cell) continue;
        hive.cells[cell] = { sid: s.id, at: now };
        hive.owner[s.id] = cell;
        changed = true;
      } else if (prev && prev !== 'busy' && key === 'busy') {
        // Back to work after being idle: the finished cell stays capped, the bee moves on to build a new one.
        hive.cells[cell] = { sid: null, at: now };
        const next = freeSlot(cell, seedOf(s.id) + now);
        if (next) {
          hive.cells[next] = { sid: s.id, at: now };
          hive.owner[s.id] = next;
          moves.push({ id: s.id, from: cell, to: next });
          arrive.set(s.id, now + 1500);
        } else {
          hive.cells[cell] = { sid: s.id, at: now };
        }
        changed = true;
      }
      if (prev !== key) { hive.last[s.id] = key; changed = true; }
    }
    for (const id of Object.keys(hive.owner)) {
      if (st.running.some((s) => s.id === id)) continue;
      const cell = hive.owner[id];
      // A finished cell stays as part of the hive; one still being built is abandoned.
      if (hive.cells[cell]) { if (hive.last[id] !== 'busy') hive.cells[cell] = { sid: null, at: now }; else delete hive.cells[cell]; }
      delete hive.owner[id]; delete hive.last[id];
      changed = true;
    }
    if (changed) try { localStorage.setItem(HIVE_KEY, JSON.stringify(hive)); } catch (e) { /* private mode */ }
    syncCodex(jobs);
  }
  // How full a session's cell is: its progress on the current work, from the best signal there is. Never full
  // (at most 85%), so the cell is always still being filled; an idle session keeps its last level (at least 60%).
  const lastLevel = new Map();
  function fillLevel(st, s) {
    const CAP = 0.85, FLOOR = 0.08;
    const scale = (p) => FLOOR + Math.max(0, Math.min(1, p)) * (CAP - FLOOR);
    if (s.st.key !== 'busy') {
      const v = Math.max(lastLevel.get(s.id) || 0, 0.6 * CAP / 0.85);
      return { v: Math.min(CAP, v), why: 'this turn is done' };
    }
    const k = sessionKitten(st, s);
    const task = (s.tasks || []).find((x) => x.v && x.v.frac != null);
    let v, why;
    if (k && k.progress != null) { v = scale(k.progress); why = `kitten progress ${k.progressLabel || Math.round(k.progress * 100) + '%'}`; }
    else if (task) { v = scale(task.v.frac); why = `${task.label}: ${fmt(task.secs)} against its usual time`; }
    else if (s.turnV && s.turnV.frac != null) { v = scale(s.turnV.frac); why = `this turn against the usual turn here`; }
    else if (s.turnSecs != null) { v = scale(1 - Math.exp(-s.turnSecs / 600)); why = `${fmt(s.turnSecs)} of work so far`; }
    else { v = FLOOR; why = 'just started'; }
    lastLevel.set(s.id, v);
    return { v, why };
  }
  // The part of a flat-top hexagon (center 0,0, radius r) below the line at fill level `lvl` (0 empty, 1 full).
  function hexBelow(r, lvl) {
    const h = r * Math.sqrt(3) / 2, y = h - lvl * 2 * h;
    const xAt = (yy) => r - Math.abs(yy) / Math.sqrt(3);
    const pts = [];
    if (y <= 0) {
      pts.push([-xAt(y), y], [xAt(y), y], [r, 0], [r / 2, h], [-r / 2, h], [-r, 0]);
    } else {
      pts.push([-xAt(y), y], [xAt(y), y], [r / 2, h], [-r / 2, h]);
    }
    return 'M' + pts.map(([a, b]) => a.toFixed(1) + ' ' + b.toFixed(1)).join('L') + 'Z';
  }
  // ---------- the hive, drawn on one canvas ----------
  // Lean: one canvas and frames only as often as the motion needs (30 a second while bees work, 15 when the hive
  // is calm, none while hidden or covered); the comb and the finished cells are drawn
  // once to an offscreen image and reused. Everything moves from its own traits and a mix of waves, so no two
  // cells or bees move in step and nothing visibly repeats.
  const map = { s: 1, ox: 0, oy: 0, w: 0, h: 0, dpr: 1, full: 1, zoom: 1, zoomTo: 1, need: 0 };
  let relayoutTimer = 0;
  const perf = { frames: 0, draw: 0, renders: 0, render: 0 };
  const H = { cells: [], capped: [], hover: null, pressed: null, flights: [], bgKey: '', bg: null, colors: null, levels: new Map(), hoverT: new Map(), frozen: new Map(), grads: new Map() };
  const heroObserver = window.ResizeObserver ? new ResizeObserver(() => layoutHive()) : null;
  let observedHero = null;
  function cssColors() {
    const cs = getComputedStyle(document.documentElement), g = (n) => cs.getPropertyValue(n).trim();
    return { cell: g('--cell'), line: g('--cell-line'), honey: g('--honey'), ready: g('--ready'), bad: g('--bad'), day: document.documentElement.dataset.theme === 'light' };
  }
  function layoutHive() {
    const hero = $('hero'), cv = $('hivecv');
    if (!hero || !cv) return;
    // The canvas keeps the full banner's height; the compact banner shows its top part, with the sessions' cells
    // lined up in one row under its text (placeCells). H.mt eases between the two (drawFrame).
    const w = hero.clientWidth, h = cv.clientHeight, cs = getComputedStyle(hero);
    map.w = w; map.h = h; map.dpr = window.devicePixelRatio || 1;
    H.mini = hero.classList.contains('mini');
    if (hero !== H.heroEl) { H.heroEl = hero; H.mt = H.mini ? 1 : 0; }
    const strip = hero.querySelector('.hello.strip');
    map.rowTop = strip ? strip.offsetTop + strip.offsetHeight + 4 : 0;
    map.miniH = parseFloat(cs.getPropertyValue('--mini-h')) || 112;
    map.full = Math.max(w / HW, h / HH);
    const pw = Math.round(w * map.dpr), ph = Math.round(h * map.dpr);
    if (cv.width !== pw || cv.height !== ph) { cv.width = pw; cv.height = ph; H.bg = null; }
    const moved = fitHive();
    if (!H.bg) map.zoom = map.zoomTo;
    placeHive();
    if (moved) {
      clearTimeout(relayoutTimer);
      relayoutTimer = setTimeout(() => render(false), 0);
    }
    wakeHive();
  }
  // Where the hive sits on the canvas at its current zoom (1 unless Codex cells need more room).
  function placeHive() {
    map.s = map.full * map.zoom;
    map.ox = map.w - HW * map.s;
    map.oy = (map.h - HH * map.full) / 2;
  }
  // Which places are in view. Only with Codex jobs running does the hive zoom out, and only until every cell fits.
  function fitHive() {
    if (!map.w) return false;
    let min = slotMinX, slots = SLOTS, zoom = 1;
    for (const z of map.need ? [1, 0.88, 0.78, 0.7, 0.62] : [1]) {
      zoom = z; slots = slotsAt(z);
      // Cells stay in the right half of what is shown (the greeting has the left), whole cells only.
      min = Math.max(820, HW - (map.w / (map.full * z)) * (z < 1 ? 0.45 : 0.5) + R * 0.4);
      if (slots.filter((k) => slotXY(k)[0] >= min).length >= map.need) break;
    }
    const moved = Math.abs(min - slotMinX) > 1 || zoom !== map.zoomTo;
    if (moved) { slotMinX = min; SLOTS = slots; map.zoomTo = zoom; }
    return moved;
  }
  // The hive's model for the canvas (called while the page renders); returns the canvas element.
  function hiveLayers(st) {
    const byId = new Map(st.running.map((s) => [s.id, s]));
    const cells = [], capped = [], codex = [...nerds.values()].filter((n) => n.k), over = new Set(codex.map((n) => n.k));
    for (const [k, c] of Object.entries(hive.cells)) {
      const [x, y] = slotXY(k);
      const s = c.sid ? byId.get(c.sid) : null;
      if (!s) { if (!over.has(k)) capped.push({ k, x, y }); continue; }
      const fill = fillLevel(st, s);
      const nm = sessName(s);
      cells.push({
        id: s.id, k, x, y, t: traits(s.id), key: s.st.key, pid: s.pid, hint: s.project.name, sname: s.name || '', stuck: !!(s.health && s.health.stuck),
        justUntil: justUntil.get(s.id) || 0, target: fill.v, name: nm.length > 11 ? nm.slice(0, 10) + '…' : nm,
        title: `${nm} · ${s.project.name} · ${s.st.label}${s.turnSecs != null ? ' · ' + fmt(s.turnSecs) : ''}${s.health ? ' · ' + s.health.why : ''} · honey: ${fill.why} (click to bring its window to the front)`,
        subs: (s.subagents || []).slice(0, 3).map((a) => traits(a.id)), landing: arrive.get(s.id) || 0,
      });
    }
    H.cells = cells.concat(codex);
    const key = capped.map((c) => c.k).join('|');
    if (key !== H.bgKey) { H.bgKey = key; H.capped = capped; H.bg = null; }
    wakeHive();
    return '<canvas class="hivecv" id="hivecv" data-key="cv" aria-hidden="true"></canvas>';
  }
  function hexCtx(c, x, y, r) {
    c.beginPath();
    for (let i = 0; i < 6; i++) { const a = Math.PI / 3 * i; const px = x + r * Math.cos(a), py = y + r * Math.sin(a); if (i) c.lineTo(px, py); else c.moveTo(px, py); }
    c.closePath();
  }
  // The stretch of a hexagon's outline from a to b (distances along it, 0..6r), as a plain path: a dash pattern on a
  // stroke is cut into pieces on the CPU every frame.
  function hexArc(c, r, a, b) {
    c.beginPath();
    const first = Math.floor(a / r);
    for (let i = first; i < 6 && i * r < b; i++) {
      const p = Math.PI / 3 * i, q = Math.PI / 3 * (i + 1);
      const u0 = Math.max(0, a / r - i), u1 = Math.min(1, b / r - i);
      const x0 = Math.cos(p), y0 = Math.sin(p), dx = Math.cos(q) - x0, dy = Math.sin(q) - y0;
      if (i === first) c.moveTo(r * (x0 + dx * u0), r * (y0 + dy * u0));
      c.lineTo(r * (x0 + dx * u1), r * (y0 + dy * u1));
    }
  }
  function honeyGradient(c, top, bottom) {
    const g = c.createLinearGradient(0, top, 0, bottom);
    g.addColorStop(0, '#ffd36b'); g.addColorStop(0.35, '#f4b334'); g.addColorStop(1, '#e09a12');
    return g;
  }
  // The comb and the cells sessions left behind: drawn once per size, theme or change.
  function drawBackground(cv) {
    const off = document.createElement('canvas');
    off.width = cv.width; off.height = cv.height;
    const c = off.getContext('2d'), col = H.colors;
    c.setTransform(map.dpr * map.s, 0, 0, map.dpr * map.s, map.dpr * map.ox, map.dpr * map.oy);
    c.lineWidth = 1.5;
    for (let q = -11; q <= 3; q++) for (let r = -6; r <= (map.zoom < 1 ? 9 : 6); r++) {
      const [x, y] = hexXY(q, r);
      if (y < -R || y > HH / map.zoom + R || x < 560) continue;
      c.globalAlpha = Math.max(0.12, 1 - Math.hypot(x - 1150, (y - CY) * 1.6) / 620);
      hexCtx(c, x, y, R - 3);
      c.fillStyle = col.cell; c.fill();
      c.strokeStyle = col.line; c.stroke();
    }
    c.globalAlpha = 0.62;
    for (const k of H.capped) {
      c.save(); c.translate(k.x, k.y);
      // A finished cell is full to the brim.
      hexCtx(c, 0, 0, R - 3); c.fillStyle = honeyGradient(c, -R, R); c.fill();
      hexCtx(c, 0, 0, R - 4); c.strokeStyle = col.honey; c.lineWidth = 2.4; c.stroke();
      c.restore();
    }
    H.bg = off;
  }
  // Small images drawn once and stamped every frame: vector paths and clips redrawn 30 times a second cost far more
  // than the motion needs. `k` is the pixel scale they are drawn at (rounded up, so they stay sharp).
  const sprites = new Map();
  function sprite(key, k, w, h, ox, oy, paint) {
    k = Math.ceil(k * 4) / 4;
    const id = key + '|' + k;
    let s = sprites.get(id);
    if (s) return s;
    if (sprites.size > 400) sprites.clear();
    const cv = document.createElement('canvas');
    cv.width = Math.max(1, Math.ceil(w * k)); cv.height = Math.max(1, Math.ceil(h * k));
    const c = cv.getContext('2d');
    c.scale(k, k); c.translate(ox, oy); paint(c);
    s = { cv, x: -ox, y: -oy, w, h };
    sprites.set(id, s);
    return s;
  }
  // Transforms as plain [a, b, c, d, e, f] arrays, set with one setTransform per draw: the canvas records every
  // save / restore / translate / scale / rotate and replays it on the GPU side, which cost more than the drawing.
  const mT = (m, x, y) => [m[0], m[1], m[2], m[3], m[0] * x + m[2] * y + m[4], m[1] * x + m[3] * y + m[5]];
  const mS = (m, sx, sy) => [m[0] * sx, m[1] * sx, m[2] * sy, m[3] * sy, m[4], m[5]];
  const mR = (m, a) => {
    const cs = Math.cos(a), sn = Math.sin(a);
    return [m[0] * cs + m[2] * sn, m[1] * cs + m[3] * sn, m[2] * cs - m[0] * sn, m[3] * cs - m[1] * sn, m[4], m[5]];
  };
  const put = (c, m) => c.setTransform(m[0], m[1], m[2], m[3], m[4], m[5]);
  const stamp = (c, m, s) => { put(c, m); c.drawImage(s.cv, s.x, s.y, s.w, s.h); };
  const pxScale = (m) => Math.hypot(m[0], m[1]);
  function beeBody(c, t) {
    const ink = '#2b1a00', rx = 9 * t.plump, ry = 6;
    c.beginPath(); c.ellipse(0, 1, rx, ry, 0, 0, Math.PI * 2);
    c.fillStyle = t.body; c.fill();
    c.save(); c.clip();
    c.fillStyle = ink;
    for (const sx of (t.stripes === 3 ? [-4.6, -0.8, 3] : [-3.6, 1.4])) c.fillRect(sx - t.stripeW / 2, -ry, t.stripeW, ry * 2 + 2);
    c.restore();
    c.strokeStyle = ink; c.lineWidth = 1; c.stroke();
    c.beginPath(); c.arc(rx + t.head * 0.55, 0, t.head, 0, Math.PI * 2); c.fillStyle = ink; c.fill();
    c.beginPath(); c.arc(rx + t.head * 0.9, -1, 0.9, 0, Math.PI * 2); c.fillStyle = '#fff'; c.fill();
    c.beginPath(); c.moveTo(rx + t.head * 0.4, -t.head * 0.8); c.quadraticCurveTo(rx + t.head * 0.4 + 2, -t.head * 0.8 - 4, rx + t.head * 0.4 + 4 + t.antenna * 0.4, -t.head * 0.8 - 4.5 + t.antenna * 0.3);
    c.lineWidth = 1; c.lineCap = 'round'; c.stroke();
    c.beginPath(); c.moveTo(-rx, 1); c.lineTo(-rx - 3, 1.6); c.lineWidth = 1.4; c.stroke();
  }
  // One bee from its traits, facing `dir` (1 right, -1 left).
  function drawBee(c, m, t, x, y, time, size, dir, droop, pollen) {
    const b = mR(mS(mT(m, x, y), dir * t.scale * size, t.scale * size), (t.tilt * Math.PI / 180) * 0.5 + (droop ? 0.35 : 0));
    const k = pxScale(b), w = t.wing;
    // Wings beat smoothly at the bee's own two rates.
    const flapA = 0.62 + 0.38 * Math.sin(time * Math.PI / (droop ? 0.6 : t.flapA));
    const flapB = 0.62 + 0.38 * Math.sin(time * Math.PI / (droop ? 0.6 : t.flapB) + 1.3);
    const wing = sprite('w' + w.toFixed(3), k, 8 * w + 2, 12 * w + 2, 4 * w + 1, 11 * w + 1, (g) => {
      g.fillStyle = 'rgba(255,255,255,0.78)'; g.strokeStyle = 'rgba(60,40,0,0.35)'; g.lineWidth = 0.8;
      g.beginPath(); g.ellipse(0, -5 * w, 4 * w, 6 * w, 0, 0, Math.PI * 2); g.fill(); g.stroke();
    });
    for (const [cx, a, fl] of [[-2, -8 + t.wingTilt, flapA], [3, 10 + t.wingTilt, flapB]]) {
      stamp(c, mS(mR(mT(b, cx, -1), a * Math.PI / 180), 1, fl), wing);
    }
    const rx = 9 * t.plump, ry = 6, top = t.head * 0.8 + 6;
    stamp(c, b, sprite('b' + t.seed, k, rx * 2 + t.head * 1.6 + 12, top + ry + 3, rx + 4, top, (g) => beeBody(g, t)));
    // Pollen baskets on the hind legs.
    if (pollen > 0.02) {
      c.fillStyle = '#f39a0b'; c.strokeStyle = '#2b1a00'; c.lineWidth = 0.8;
      for (const px of [-2.6, 1.8]) {
        c.beginPath(); c.arc(px, ry + 1.2, 2.6 * pollen, 0, Math.PI * 2); c.fill(); c.stroke();
      }
    }
  }
  // A worker bee (sub-agent) helps its session's bee: it rests in the cell, flies out to forage and comes back
  // carrying pollen, each on its own rhythm. Returns a point in cell space at home, in hive space while away.
  function workerAt(cell, st2, i, time) {
    const ph2 = (st2.seed % 991) / 157.7, [bx, by, d] = beeAt(st2, time, ph2);
    const hx = [-18, 18, 0, -9, 9][i % 5] + bx * 0.6, hy = [8, 6, 16, 20, 20][i % 5] + by * 0.5;
    const P = 13 + (st2.seed % 900) / 100, u = (time + ((st2.seed >>> 3) % 977) / 977 * P) / P;
    const n = Math.floor(u), k = u - n;
    if (H.mt > 0 || cell.stuck || k < 0.32) return { x: hx, y: hy, dir: d, pollen: 0, away: false };
    if (k >= 0.84) return { x: hx, y: hy, dir: d, pollen: Math.max(0, 1 - (k - 0.84) / 0.1), away: false };
    const r = rng((st2.seed ^ Math.imul(n + 1, 0x9e3779b1)) >>> 0);
    const side = r() < 0.5 ? -1 : 1;
    const ax = cell.x + hx, ay = cell.y + hy;
    // Forage within the part of the banner that is on screen.
    const left = Math.max(30, -map.ox / map.s + 24);
    const tx = Math.max(left, Math.min(HW - 30, ax + side * (100 + r() * 90)));
    const ty = Math.max(18, Math.min(HH - 18, ay - 70 + r() * 110));
    const lift = 30 + r() * 30;
    const bez = (s, x0, y0, x1, y1, bend) => {
      const cx = (x0 + x1) / 2, cy = Math.min(y0, y1) - bend, m = 1 - s;
      return [m * m * x0 + 2 * m * s * cx + s * s * x1, m * m * y0 + 2 * m * s * cy + s * s * y1];
    };
    const ease = (s) => s * s * (3 - 2 * s);
    if (k < 0.5) {
      const [x, y] = bez(ease((k - 0.32) / 0.18), ax, ay, tx, ty, lift);
      return { x, y, dir: tx >= ax ? 1 : -1, pollen: 0, away: true };
    }
    if (k < 0.64) {
      const s = (k - 0.5) / 0.14, env = Math.sin(Math.PI * s);
      return { x: tx + bx * 0.5 * env, y: ty + by * 0.5 * env, dir: d, pollen: s, away: true };
    }
    const [x, y] = bez(ease((k - 0.64) / 0.2), tx, ty, ax, ay, lift * 0.6);
    return { x, y, dir: ax >= tx ? 1 : -1, pollen: 1, away: true };
  }
  // Where a bee is around its home point: a mix of waves at its own rates (never repeating, never in step).
  function beeAt(t, time, ph) {
    const x = 11 * Math.sin(time * t.fx1 + ph) + 5 * Math.sin(time * t.fx2 + ph * 2.1);
    const y = 7 * Math.sin(time * t.fy1 + ph * 0.7) + 3 * Math.sin(time * t.fy2 + ph * 3.3);
    const vx = 11 * t.fx1 * Math.cos(time * t.fx1 + ph) + 5 * t.fx2 * Math.cos(time * t.fx2 + ph * 2.1);
    return [x, y, vx >= 0 ? 1 : -1];
  }
  // The part of a polygon inside the hexagon of radius r (a convex clip done here, so the canvas needs no clip).
  const HEX = [0, 1, 2, 3, 4, 5].map((i) => [Math.cos(Math.PI / 3 * i), Math.sin(Math.PI / 3 * i)]);
  function inHex(pts, r) {
    for (let i = 0; i < 6; i++) {
      const [ax, ay] = HEX[i], [bx, by] = HEX[(i + 1) % 6];
      const side = (p) => (bx - ax) * r * (p[1] - ay * r) - (by - ay) * r * (p[0] - ax * r);
      const inner = side([0, 0]) > 0, out = [];
      for (let j = 0; j < pts.length; j++) {
        const p = pts[j], q = pts[(j + 1) % pts.length], sp = side(p), sq = side(q);
        if ((sp > 0) === inner) out.push(p);
        if ((sp > 0) !== (sq > 0)) { const u = sp / (sp - sq); out.push([p[0] + (q[0] - p[0]) * u, p[1] + (q[1] - p[1]) * u]); }
      }
      pts = out;
      if (!pts.length) break;
    }
    return pts;
  }
  function drawCell(c, m, cell, now, time) {
    const t = cell.t, col = H.colors, ph = (t.seed % 997) / 158.7;
    // A stuck cell holds still: its clock stops where it got stuck.
    if (cell.stuck) { if (!H.frozen.has(cell.id)) H.frozen.set(cell.id, time); } else H.frozen.delete(cell.id);
    const tt = H.frozen.has(cell.id) ? H.frozen.get(cell.id) : time;
    // Eased state: hover lift, honey level.
    let hv = H.hoverT.get(cell.k) || 0;
    hv += ((H.hover === cell.k ? 1 : 0) - hv) * 0.22;
    H.hoverT.set(cell.k, hv);
    let lv = H.levels.get(cell.id);
    lv = lv == null ? cell.target : lv + (cell.target - lv) * 0.035;
    H.levels.set(cell.id, lv);
    let sc = 1 + 0.07 * hv - (H.pressed === cell.k ? 0.07 : 0);
    const since = 4200 - (cell.justUntil - now);
    if (cell.justUntil > now && since < 900) sc *= 1 + 0.1 * Math.sin(since / 900 * Math.PI);
    let cm = mT(m, cell.x, cell.y - 4 * hv);
    if (cell.key === 'asks') cm = mR(cm, 0.09 * Math.sin(time * 9) * Math.pow(Math.max(0, Math.sin(time * t.wobble * 0.7 + ph)), 12));
    cm = mS(cm, sc, sc);
    put(c, cm);
    // The honey reaches the comb's own wall (drawn at R - 3 in the background), so no gap shows at the edge,
    // also where the wall under construction has gaps.
    const r = R - 4, rIn = R - 3, h = rIn * Math.sqrt(3) / 2;
    // Liquid honey inside the hexagon: its level is the session's progress; it sloshes and its surface waves.
    const calm = cell.key !== 'busy';
    const ang = (calm ? 0.025 : 0.075) * (0.7 * Math.sin(tt * t.slosh1 + ph) + 0.3 * Math.sin(tt * t.slosh2 + ph * 1.7));
    const surf = h - lv * 2 * h, amp = calm ? 0.7 : 1.5, dir = t.waveBack ? -1 : 1;
    const wave = [[-r - 8, R + 8]];
    for (let x = -r - 8; x <= r + 8; x += 3) {
      wave.push([x, surf + Math.tan(ang) * x + amp * Math.sin(x * 0.21 + tt * t.waveSpeed * dir + ph) + amp * 0.4 * Math.sin(x * 0.53 - tt * 1.3 + ph * 2)]);
    }
    wave.push([r + 8, R + 8]);
    const honey = inHex(wave, rIn);
    if (honey.length > 2) {
      c.beginPath(); c.moveTo(honey[0][0], honey[0][1]);
      for (let i = 1; i < honey.length; i++) c.lineTo(honey[i][0], honey[i][1]);
      c.closePath();
      // One gradient per surface height (to half a pixel), not a new one per cell per frame.
      const gk = Math.round(surf * 2);
      let g = H.grads.get(gk);
      if (!g) { if (H.grads.size > 200) H.grads.clear(); g = honeyGradient(c, gk / 2 - 4, h); H.grads.set(gk, g); }
      c.fillStyle = g;
      c.globalAlpha = cell.stuck ? 0.55 : 0.92; c.fill(); c.globalAlpha = 1;
    }
    // Walls: under construction while working (they grow and settle, never quite close), closed when idle.
    if (cell.key === 'busy') {
      stamp(c, cm, sprite(`d${col.line}${r}`, pxScale(cm), 2 * r + 4, 2 * r + 4, r + 2, r + 2, (g) => {
        g.lineJoin = 'round'; hexCtx(g, 0, 0, r); g.setLineDash([3, 4]); g.strokeStyle = col.line; g.lineWidth = 1.4; g.stroke();
      }));
      const per = 6 * r, start = (ph % 1) * per;
      const prog = 0.55 + 0.4 * (0.5 + 0.5 * (0.6 * Math.sin(tt * t.buildA + ph) + 0.4 * Math.sin(tt * t.buildB + ph * 2.3)));
      hexArc(c, r, start, Math.min(per, start + per * prog));
      c.lineJoin = 'round'; c.strokeStyle = cell.stuck ? col.bad : col.honey; c.lineWidth = 3; c.stroke();
    } else {
      const asks = cell.key === 'asks', wall = cell.key === 'ready' ? col.ready : col.honey, ink = asks ? col.bad : col.ready;
      stamp(c, cm, sprite(`c${asks}${wall}${ink}${r}`, pxScale(cm), 2 * r + 6, 2 * r + 6, r + 3, r + 3, (g) => {
        g.lineJoin = 'round'; hexCtx(g, 0, 0, r); g.strokeStyle = wall; g.lineWidth = 2.4; g.stroke();
        g.textAlign = 'center'; g.fillStyle = ink;
        g.font = asks ? '800 24px Figtree, Segoe UI, sans-serif' : '800 18px Figtree, Segoe UI, sans-serif';
        g.fillText(asks ? '?' : '✓', 0, asks ? 2 : -2);
      }));
    }
    const lab = label(cell.name, H.mt > 0.5 ? 1.3 : 1);
    c.drawImage(lab.cv, -lab.w / 2, R * 0.52 - lab.base, lab.w, lab.h);
    // The session's bee (after its flight has landed) and a small worker bee per sub-agent.
    if (cell.key === 'busy' && cell.landing <= now) {
      const [bx, by, d] = beeAt(t, cell.stuck ? tt * 0.25 : time, ph);
      drawBee(c, cm, t, bx, by - 10 + (cell.stuck ? 3 : 0), time, 1, d, cell.stuck);
    }
    cell.subs.forEach((st2, i) => {
      const w = workerAt(cell, st2, i, time);
      if (w.away) H.away.push([st2, w]);
      else drawBee(c, cm, st2, w.x, w.y, time, 0.62, w.dir, false, w.pollen);
    });
  }
  // A cell's name, drawn once into a small image at the canvas's pixel scale (text shaping every frame is costly).
  const labels = new Map();
  function label(name, size) {
    const k = H.labelK || map.dpr * map.s, key = name + '|' + k.toFixed(3) + '|' + size;
    let l = labels.get(key);
    if (l) return l;
    if (labels.size > 64) labels.clear();
    const font = `700 ${(10.5 * size).toFixed(1)}px Figtree, Segoe UI, sans-serif`;
    const m = document.createElement('canvas').getContext('2d');
    m.font = font;
    const w = Math.ceil(m.measureText(name).width) + 8, h = Math.ceil(18 * size), base = Math.round(13 * size);
    const cv = document.createElement('canvas');
    cv.width = Math.max(1, Math.ceil(w * k)); cv.height = Math.ceil(h * k);
    const c = cv.getContext('2d');
    c.scale(k, k); c.font = font; c.textAlign = 'center';
    c.lineWidth = 3; c.lineJoin = 'round'; c.strokeStyle = 'rgba(255,236,176,0.85)'; c.strokeText(name, w / 2, base);
    c.fillStyle = '#2b1a00'; c.fillText(name, w / 2, base);
    l = { cv, w, h, base };
    labels.set(key, l);
    return l;
  }
  function drawFlights(c, m, now, time) {
    for (const f of H.flights) {
      let k = (now - f.t0) / f.dur;
      k = k < 0.5 ? 4 * k * k * k : 1 - Math.pow(-2 * k + 2, 3) / 2;
      const p = f.pts, n = p.length - 1, seg = Math.min(n - 1, Math.floor(k * n)), u = k * n - seg;
      // Smooth through the points (Catmull-Rom).
      const P = (i) => p[Math.max(0, Math.min(n, i))];
      const [p0, p1, p2, p3] = [P(seg - 1), P(seg), P(seg + 1), P(seg + 2)];
      const cr = (a, b, cc, dd) => 0.5 * (2 * b + (-a + cc) * u + (2 * a - 5 * b + 4 * cc - dd) * u * u + (-a + 3 * b - 3 * cc + dd) * u * u * u);
      const x = cr(p0[0], p1[0], p2[0], p3[0]), y = cr(p0[1], p1[1], p2[1], p3[1]);
      const dir = p2[0] >= p1[0] ? 1 : -1;
      drawBee(c, m, f.t, x, y + 2 * Math.sin(time * 7 + f.t0), time, 1, dir, false);
    }
  }
  // ---------- Codex cells: nerdy bees ----------
  // Every running Codex job has a cell of its own: research fills with books, a build with the thing being built, and a
  // scholar or builder bee works in it. The cells live beside `hive` (never in it), so counts and saved cells stay the
  // Claude sessions' own; a finished honey cell under one is only covered and shows again when the job ends.
  const nerds = new Map();          // job id -> its cell (the same object for the job's whole life)
  const LOOKS_KEY = 'am-codex-v1';
  const RESEARCH = ['A1', 'A2', 'A3', 'A4', 'A5', 'A6'], BUILD = ['B1', 'B2', 'B3', 'B4'];
  const HELPS = { A1: 0, A3: 1, A5: 2, B1: 0, B2: 1, B4: 2 };
  let looks;
  try { looks = JSON.parse(localStorage.getItem(LOOKS_KEY)); } catch (e) { looks = null; }
  if (!looks || typeof looks !== 'object') looks = {};
  function codexJobs(st) {
    return ((st.codex && st.codex.jobs) || []).filter((j) => !j.state || j.state === 'running')
      .map((j) => ({ id: `cx${j.pid}-${j.created}`, kind: j.kind === 'build' ? 'build' : 'research', job: j }));
  }
  function codexSlot() {
    const taken = new Set([...nerds.values()].map((n) => n.k));
    const near = (a, b) => { const [ax, ay] = slotXY(a), [bx, by] = slotXY(b); return Math.hypot(ax - CX, ay - CY) - Math.hypot(bx - CX, by - CY); };
    const free = SLOTS.filter((k) => inView(k) && !taken.has(k) && !hive.cells[k]).sort(near);
    if (free.length) return free[0];
    const old = Object.entries(hive.cells).filter(([k, c]) => !c.sid && inView(k) && !taken.has(k)).sort((a, b) => a[1].at - b[1].at);
    return old.length ? old[0][0] : null;
  }
  function syncCodex(jobs) {
    const ids = new Set(jobs.map((j) => j.id));
    let changed = false;
    for (const id of nerds.keys()) if (!ids.has(id)) nerds.delete(id);
    for (const id of Object.keys(looks)) if (!ids.has(id)) { delete looks[id]; changed = true; }
    for (const { id, kind, job } of jobs) {
      const pool = kind === 'build' ? BUILD : RESEARCH, seed = seedOf(id);
      if (!pool.includes(looks[id])) {
        const used = new Set(Object.values(looks));
        const order = pool.map((_, i) => pool[(seed + i) % pool.length]);
        looks[id] = order.find((l) => !used.has(l)) || order[0];
        changed = true;
      }
      let n = nerds.get(id);
      if (!n || n.cx.look !== looks[id]) {
        n = { id, k: null, x: 0, y: 0, key: 'busy', subs: [], cx: { look: looks[id], kind, seed, t: traits(id), ph: (seed % 997) / 158.7, n: -1, at: 0, top: null } };
        const l = n.cx.look, first = HELPS[l] == null ? seed % 3 : HELPS[l];
        n.cx.pile = l === 'A2' || (l !== 'A1' && l !== 'A3' && (seed >>> 5) % 2 === 1);
        n.cx.dir = kind === 'build' || (seed >>> 7) % 2 ? -1 : 1;
        n.cx.helpers = [first, (first + 1 + (seed >>> 9) % 2) % 3].map((i) => (kind === 'build' ? 'D' : 'C') + (i + 1));
        nerds.set(id, n);
      }
      const who = String(job.session || job.project || 'Codex');
      n.name = who.length > 11 ? who.slice(0, 10) + '…' : who;
      n.who = who; n.what = job.title || '';
      n.cx.since = job.started || job.created || Date.now();
      n.cx.subs = Math.max(0, Math.min(2, job.subs | 0));
      // A Claude session's cell goes first: one that needs this place moves the job's cell over.
      if (n.k && inView(n.k) && !(hive.cells[n.k] && hive.cells[n.k].sid)) continue;
      const had = n.k;
      n.k = null; n.k = codexSlot();
      if (n.k && !had) [n.x, n.y] = slotXY(n.k);
    }
    if (changed) try { localStorage.setItem(LOOKS_KEY, JSON.stringify(looks)); } catch (e) { /* private mode */ }
  }
  const codexTitle = (n) => `Codex for ${n.who}${n.what ? ' · ' + n.what : ''} · ${fmt((Date.now() - n.cx.since) / 1000)}`;

  const drawCodex = (() => {
    const INK = '#2b1a00', CREAM = '#fff4d8', HONEY = '#f5b83d', WAX = '#ffe09a', WOOD = '#8a5a2c', STEEL = '#c3ccd2', GLASS = '#8fd0d8', PETAL = '#f7b3b8', SKIN = '#3a2509';
    const RED = '#c9503c', TEAL = '#3d8f8a', PLUM = '#8a5a9c', GREEN = '#5c9a55', NAVY = '#4668a8', RUST = '#d9772f', ROSE = '#e58a92';
    const TINTS = [RED, TEAL, HONEY, NAVY, ROSE, GREEN, PLUM, RUST], FLOOR = 15, HEAD = 6.4, TAU = Math.PI * 2;
    const still = matchMedia('(prefers-reduced-motion: reduce)');
    const mix = (a, b, u) => '#' + [1, 3, 5].map((i) => { const p = parseInt(a.substr(i, 2), 16), q = parseInt(b.substr(i, 2), 16); return Math.round(p + (q - p) * u).toString(16).padStart(2, '0'); }).join('');
    const light = (h, u) => mix(h, '#ffffff', u), dark = (h, u) => mix(h, INK, u);
    const poly = (c, pts) => { c.beginPath(); pts.forEach(([x, y]) => c.lineTo(x, y)); c.closePath(); };
    const oval = (c, x, y, rx, ry, a = 0) => { c.beginPath(); c.ellipse(x, y, rx, ry, a, 0, TAU); };
    const box = (c, x, y, w, h, r) => { c.beginPath(); c.roundRect(x, y, w, h, r); };
    const hex = (c, x, y, r, rot = 0) => { c.beginPath(); for (let i = 0; i < 6; i++) c.lineTo(x + r * Math.cos(Math.PI / 3 * i + rot), y + r * Math.sin(Math.PI / 3 * i + rot)); c.closePath(); };
    const ink = (c, fill, lw = 1, stroke = INK) => { c.fillStyle = fill; c.fill(); if (lw) { c.lineWidth = lw; c.strokeStyle = stroke; c.lineJoin = 'round'; c.stroke(); } };
    const pen = (c, color, lw) => { c.strokeStyle = color; c.lineWidth = lw; c.lineCap = 'round'; c.lineJoin = 'round'; c.stroke(); };
    const line = (c, pts, color, lw) => { c.beginPath(); pts.forEach(([x, y]) => c.lineTo(x, y)); pen(c, color, lw); };
    const curve = (c, x0, y0, x1, y1, x2, y2, color, lw) => { c.beginPath(); c.moveTo(x0, y0); c.quadraticCurveTo(x1, y1, x2, y2); pen(c, color, lw); };
    const at = (c, x, y, a, fn) => { c.save(); c.translate(x, y); c.rotate(a); fn(c); c.restore(); };
    // A thin cream rim around a drawing, so a dark head stays readable on a dark cell.
    function rim(c, fn) {
      const layer = () => { const o = document.createElement('canvas'); o.width = c.canvas.width; o.height = c.canvas.height; return o; };
      const a = layer(), g = a.getContext('2d'), m = c.getTransform();
      g.setTransform(m); fn(g);
      const b = layer(), t = b.getContext('2d');
      t.drawImage(a, 0, 0); t.globalCompositeOperation = 'source-in'; t.fillStyle = '#ffe9b4'; t.fillRect(0, 0, b.width, b.height);
      c.setTransform(1, 0, 0, 1, 0, 0);
      for (let i = 0; i < 12; i++) c.drawImage(b, Math.cos(i * Math.PI / 6) * 0.75 * m.a, Math.sin(i * Math.PI / 6) * 0.75 * m.a);
      c.drawImage(a, 0, 0);
    }
    const part = (key, k, x, y, w, h, fn) => sprite('cx' + key, k, w, h, -x, -y, (c) => rim(c, fn));

    // Books: lying (x, y is the middle of its foot), standing, open.
    function flatBook(c, x, y, w, h, col, flip) {
      c.save(); c.translate(x, y); if (flip) c.scale(-1, 1);
      box(c, -w / 2, -h, w, h, [h * 0.45, 0.6, 0.6, h * 0.45]); ink(c, col, 0.9);
      c.fillStyle = CREAM; c.fillRect(-w / 2 + h * 0.75, -h * 0.76, w - h * 0.75, h * 0.52);
      c.restore();
    }
    function upBook(c, x, y, w, h, col, deco, fine) {
      box(c, x, y - h, w, h, 0.7); ink(c, col, 0.9);
      c.fillStyle = light(col, 0.62);
      if (fine && deco === 1) { hex(c, x + w / 2, y - h * 0.62, w * 0.28); c.fill(); return; }
      c.fillRect(x + 0.8, y - h + 2.4, w - 1.6, 1.6);
      if (fine && !deco) c.fillRect(x + 0.8, y - 3, w - 1.6, 0.9);
    }
    function openBook(c, x, y, w, col, fine) {
      c.save(); c.translate(x, y);
      poly(c, [[-w - 1.4, -2.6], [w + 1.4, -2.6], [w + 3, 5], [1.4, 5.6], [0, 6.4], [-1.4, 5.6], [-w - 3, 5]]); ink(c, col, 1);
      for (const s of [-1, 1]) {
        c.beginPath(); c.moveTo(0, -2.2); c.quadraticCurveTo(s * w * 0.45, -5.4, s * w, -3.4); c.lineTo(s * (w + 1.4), 3.4); c.quadraticCurveTo(s * w * 0.5, 1.6, 0, 5); c.closePath(); ink(c, CREAM, 0.8);
        for (let i = 0; i < (fine ? 3 : 2); i++) curve(c, s * 2.4, -1 + i * 2.2, s * w * 0.5, -2.8 + i * 2, s * (w - 1.4), -1.4 + i * 2, '#b79b68', fine ? 0.5 : 0.8);
      }
      c.restore();
    }

    // Hats: 0,0 is the middle of the head, h its radius.
    const HATS = {
      mortar(c, h, o, fine) {
        const y = -h * 1.13, b = 1.6, s = o.side || -1, ex = s * h * (b - 0.22), len = o.len || 4;
        c.beginPath(); c.moveTo(-h * 0.82, -h * 0.5); c.quadraticCurveTo(0, -h * 0.82, h * 0.82, -h * 0.5); c.lineTo(h * 0.74, y); c.lineTo(-h * 0.74, y); c.closePath(); ink(c, dark(o.color, 0.28), 0.9);
        poly(c, [[-h * b, y + 0.1], [0.1 * h, y - h * 0.52], [h * b, y - 0.1], [-0.1 * h, y + h * 0.5]]); ink(c, light(o.color, 0.1), 1);
        if (fine) line(c, [[-h * b + 1.6, y], [0.1 * h, y - h * 0.4]], light(o.color, 0.45), 0.5);
        curve(c, 0, y, ex * 0.5, y - 0.6, ex, y + 0.6, o.tassel, 1.2); line(c, [[ex, y + 0.6], [ex, y + len]], o.tassel, 1.2);
        poly(c, [[ex - 0.7, y + len], [ex + 0.7, y + len], [ex + 1.6, y + len + 3], [ex - 1.6, y + len + 3]]); ink(c, o.tassel, fine ? 0.6 : 0);
      },
      tam(c, h, o, fine) {
        const y = -h * 1.08, s = o.side || -1;
        c.beginPath(); c.moveTo(-h * 1.38, y + 0.5); c.bezierCurveTo(-h * 1.5, y - h * 0.78, h * 1.3, y - h * 0.95, h * 1.4, y + 0.1); c.bezierCurveTo(h * 1.3, y + h * 0.5, -h * 1.2, y + h * 0.6, -h * 1.38, y + 0.5); ink(c, o.color, 1);
        if (fine) for (const k of [-0.6, 0, 0.6]) curve(c, 0, y - h * 0.5, k * h, y - h * 0.3, k * h * 1.4, y + h * 0.2, dark(o.color, 0.35), 0.5);
        c.beginPath(); c.moveTo(-h * 0.86, -h * 0.5); c.quadraticCurveTo(0, -h * 0.84, h * 0.86, -h * 0.5); c.lineTo(h * 0.8, -h * 0.86); c.quadraticCurveTo(0, -h * 1.16, -h * 0.8, -h * 0.86); c.closePath(); ink(c, o.tassel, 0.8);
        curve(c, 0, y - h * 0.52, h * 0.9 * s, y - h * 0.9, h * 1.35 * s, y, o.tassel, 1.2);
        oval(c, h * 1.38 * s, y + 1, 1.1, 1.7); ink(c, o.tassel, 0);
      },
      hard(c, h, o, fine) {
        c.beginPath(); c.moveTo(-h * 1.1, -h * 0.42); c.bezierCurveTo(-h * 1.15, -h * 1.95, h * 1.1, -h * 2, h * 1.1, -h * 0.42); c.closePath(); ink(c, o.color, 1);
        if (!o.lamp && !o.badge) { c.beginPath(); c.moveTo(-h * 0.26, -h * 0.5); c.quadraticCurveTo(-h * 0.3, -h * 1.5, -h * 0.05, -h * 1.6); c.lineTo(h * 0.34, -h * 1.56); c.quadraticCurveTo(h * 0.32, -h * 1.3, h * 0.36, -h * 0.5); c.closePath(); ink(c, light(o.color, 0.32), fine ? 0.6 : 0); }
        if (fine) curve(c, -h * 0.82, -h * 0.75, -h * 0.75, -h * 1.25, -h * 0.45, -h * 1.42, light(o.color, 0.7), 0.8);
        box(c, -h * 1.24, -h * 0.6, h * 2.86, h * 0.34, h * 0.17); ink(c, light(o.color, 0.14), 0.9);
        if (o.lamp) { oval(c, h * 0.8, -h * 1.02, h * 0.38, h * 0.38); ink(c, '#fffbe0', 0.9); }
        if (o.badge) { hex(c, h * 0.06, -h * 1.06, h * 0.38); ink(c, HONEY, 0.8); }
        if (o.muffs) { box(c, -h * 1.12, -h * 0.36, h * 0.5, h * 0.92, h * 0.24); ink(c, o.muffs, 0.8); }
      },
      // An open book worn as a roof.
      book(c, h, o) {
        const y = -h * 0.8;
        poly(c, [[0, y - 4.4], [-8, y + 0.8], [-7.4, y + 3], [0, y - 1.8], [7.4, y + 3], [8, y + 0.8]]); ink(c, CREAM, 0.8);
        poly(c, [[0, y - 6], [-9, y - 0.2], [-8.4, y + 1.6], [0, y - 3.8], [8.4, y + 1.6], [9, y - 0.2]]); ink(c, o.color, 0.9);
      },
    };

    // ---------- the cast (all face right; drawn in the app's own bee units) ----------
    const arm = (x, y) => (c) => curve(c, 6.6, 5, (x + 7) / 2, y + 4, x, y, INK, 1.4);
    const page = (c, x, y) => at(c, x, y, 0.14, (c) => { poly(c, [[-5, -4.6], [4.6, -4.6], [5.6, 5.4], [-5.8, 5.4]]); ink(c, '#fffaf0', 1); for (const q of [-1.6, 1.8]) line(c, [[-2.8, q], [2.8, q]], NAVY, 1.1); });
    const pencil = (c) => { poly(c, [[0, 0], [2.8, -1.4], [2.8, 1.4]]); ink(c, CREAM, 0.7); c.beginPath(); c.rect(2.8, -1.4, 7, 2.8); ink(c, RUST, 0.7); c.beginPath(); c.rect(9.8, -1.4, 2, 2.8); ink(c, ROSE, 0.7); };
    const CAST = {
      A1: { body: '#f5b83d', look: [0.4, 0.8], glasses: ['round', '#e9a92c'], hat: ['mortar', { color: NAVY, tassel: '#ffd24a' }], tilt: -0.04 },
      A2: { body: '#ffd98a', three: true, plump: 1.1, nap: true, nod: 2.6, glasses: ['round', '#d8dfe4'], hat: ['mortar', { color: PLUM, tassel: '#ffe3a0', side: 1, len: 3.4 }], tilt: 0.2, fold: true },
      A3: { body: '#efa21d', look: [0.5, 0.7], mouth: 'tongue', glasses: ['square', '#e4573d'], hat: ['mortar', { color: GREEN, tassel: '#fff1c2' }], tilt: -0.1, arm: arm(13, 7.4) },
      A4: { body: '#e8952a', three: true, plump: 0.92, look: [0.1, -0.1], mouth: 'flat', glasses: ['round', '#6fa3bd', 0.34], hat: ['mortar', { color: '#b8453c', tassel: '#ffd24a' }], tilt: -0.12 },
      A5: { body: '#ffcf6b', look: [0.5, -0.2], mouth: 'grin', glasses: ['cat', '#ff6f8b'], hat: ['mortar', { color: TEAL, tassel: '#ff9f6b' }], tilt: -0.08, arm: arm(22.6, 1.6) },
      A6: { body: '#d98a14', three: true, plump: 1.06, look: [0.4, 0.3], mouth: 'none', glasses: ['round', '#ffd24a'], hat: ['tam', { color: '#b0404f', tassel: '#ffd24a' }], tache: true, arm: arm(20.6, 8.6) },
      B1: { body: '#ffd24a', look: [0.6, 0.3], mouth: 'grin', hat: ['hard', { color: '#ffc21f' }], arm: arm(17, 4), build: 'house' },
      B2: { body: '#efa21d', three: true, plump: 1.06, look: [0.5, 0.1], mouth: 'tongue', glasses: ['square', '#5b6a74', 0.46, '#bfe6ea'], hat: ['hard', { color: '#ef6f2e', lamp: true }], arm: arm(17, 5), build: 'rocket' },
      B3: { body: '#ffcf6b', plump: 0.94, look: [0.6, 0.3], hat: ['hard', { color: '#f4efe2', badge: true }], tilt: -0.06, arm: arm(19, 5.6), build: 'mill' },
      B4: { body: '#e8952a', look: [0.6, 0.3], mouth: 'flat', hat: ['hard', { color: '#3fa7a0', muffs: '#ffd24a' }], arm: arm(17, 4.6), build: 'boat' },
      C1: { body: '#ffd24a', look: [0.4, 0.4], glasses: ['round', '#e9a92c'], hat: ['mortar', { color: NAVY, tassel: '#ffd24a', side: 1 }], item: (c) => page(c, 5, 13.4) },
      C2: { body: '#f7c14f', three: true, plump: 0.88, look: [0.4, 0.2], glasses: ['square', '#e4573d'], hat: ['book', { color: GREEN }], item: (c) => at(c, 0.6, 14.4, -0.5, pencil) },
      C3: { body: '#ffcf6b', look: [0.4, 0.3], glasses: ['cat', '#ff6f8b'], hat: ['tam', { color: TEAL, tassel: '#ff9f6b' }], item: (c) => at(c, 5, 13, 0.1, (c) => { box(c, -4.6, -5.2, 9.2, 10.4, 0.8); ink(c, PLUM, 1); hex(c, 0.4, 0, 2.4); ink(c, '#ffd24a', 0.7); }) },
      D1: { body: '#f5b83d', look: [0.5, 0.5], hat: ['hard', { color: '#ffc21f' }], item: (c) => { hex(c, 3, 13.4, 5.8, Math.PI / 6); ink(c, WAX, 1.1); hex(c, 3, 13.4, 2.6, Math.PI / 6); ink(c, '#f2bf55', 0.8, '#c98a2a'); } },
      D2: { body: '#e8952a', three: true, look: [0.5, 0], hat: ['hard', { color: '#ef6f2e', badge: true }], item: (c) => at(c, 4, 12.4, 0.5, (c) => { c.beginPath(); c.rect(-1.6, 0, 3.2, 7); ink(c, STEEL, 0.9); hex(c, 0, -1, 4); ink(c, '#dfe5e8', 1); }) },
      D3: { body: '#ffd98a', plump: 0.9, look: [0.5, 0.4], hat: ['hard', { color: '#3fa7a0' }], item: (c) => { box(c, -10, 9.4, 27, 5, 0.8); ink(c, '#c48a4a', 1); line(c, [[-6.6, 11.9], [8, 11.9]], WOOD, 0.9); } },
    };
    function face(c, s, fine, blink) {
      const h = HEAD, g = s.glasses, y = 1, X = [-1.4, 4.3], shut = s.nap || blink, col = g && g[1];
      X.forEach((x, i) => {
        const r = i ? 2.65 : 3, look = s.look || [0, 0];
        if (!g) {
          if (shut) { c.beginPath(); c.arc(x, y, r * 0.55, 0.15 * Math.PI, 0.85 * Math.PI); pen(c, CREAM, 0.9); return; }
          oval(c, x, y, r * 0.72, r * 0.95); ink(c, '#fff', 0);
          oval(c, x + look[0], y + look[1], r * 0.4, r * 0.52); ink(c, INK, 0); return;
        }
        if (g[0] === 'square') box(c, x - r, y - r * 0.86, r * 2, r * 1.72, r * 0.3);
        else if (g[0] === 'cat') {
          // Upswept corners, wide apart: the pointed tips carry the shape when it is tiny.
          const q = i ? 1 : -1;
          c.beginPath(); c.moveTo(x - q * r * 0.86, y - r * 0.6); c.lineTo(x + q * r * (i ? 1.5 : 1.36), y - r * 1.36); c.bezierCurveTo(x + q * r * 1.15, y + r * 1.25, x - q * r * 0.86, y + r * 1.25, x - q * r * 0.86, y - r * 0.6); c.closePath();
        } else oval(c, x, y, r, r);
        ink(c, s.nap ? '#8fb3b5' : g[3] || '#fffdf6', g[0] === 'cat' ? 1.05 : 1.1, col);
        if (shut) { c.beginPath(); c.arc(x, y + 0.2, r * 0.5, 0.1 * Math.PI, 0.9 * Math.PI); pen(c, INK, 0.9); return; }
        const e = r * (g[2] || 0.44);
        oval(c, x + look[0], y + look[1] + (g[0] === 'cat' ? 0.3 : 0), e, e * 1.08); ink(c, INK, 0);
        if (fine) { oval(c, x + look[0] + 0.4, y + look[1] - 0.5, 0.38, 0.38); ink(c, '#fff', 0); }
      });
      if (g) { line(c, [[1.4, y - 0.2], [1.8, y - 0.2]], col, 1.1); line(c, [[-4.4, y - 0.4], [-h * 0.95, y - 1]], col, 0.9); }
      if (s.tache) for (const q of [-1, 1]) { c.beginPath(); c.moveTo(1.7, 3.5); c.quadraticCurveTo(1.7 + q * 3.4, 2.8, 1.7 + q * 6.4, 6.4); c.quadraticCurveTo(1.7 + q * 2.6, 7.4, 1.7, 5.4); c.closePath(); ink(c, '#fffaf0', fine ? 0.6 : 0.5); }
      if (!fine) return;
      for (const x of [-3.8, 5.6]) { oval(c, x, h * 0.62, 1, 0.65); ink(c, 'rgba(240,120,90,0.75)', 0); }
      const mx = 1.6, my = h * 0.7, mo = s.mouth || 'smile';
      if (mo === 'none') return;
      c.beginPath();
      if (s.nap) { c.ellipse(mx, my + 0.2, 0.7, 0.9, 0, 0, TAU); ink(c, '#d2614e', 0); return; }
      if (mo === 'grin') { c.moveTo(mx - 1.4, my - 0.4); c.quadraticCurveTo(mx, my + 2.2, mx + 1.4, my - 0.4); ink(c, '#fff', 0); return; }
      c.moveTo(mx - 1.2, my); if (mo === 'flat') c.lineTo(mx + 1.2, my); else c.quadraticCurveTo(mx, my + 1.2, mx + 1.2, my - 0.1);
      pen(c, CREAM, 0.7);
      if (mo === 'tongue') { oval(c, mx + 0.8, my + 0.9, 0.65, 0.8); ink(c, '#f08a8a', 0); }
    }
    // The app's bee (beeBody) with a head big enough for a face.
    function body(c, s, fine, blink, item) {
      const rx = 9 * (s.plump || 1), ry = 6, hx = rx + HEAD * 0.42, hy = -2.4 + (s.nod || 0);
      line(c, [[-rx, 1], [-rx - 3, 1.6]], INK, 1.4);
      if (item) { line(c, [[0, 6], [1, 10]], INK, 1.3); line(c, [[5, 5.6], [6, 9.6]], INK, 1.3); s.item(c); }
      oval(c, 0, 1, rx, ry); c.fillStyle = s.body; c.fill();
      c.save(); c.clip(); c.fillStyle = INK;
      for (const x of (s.three ? [-5.8, -2, 1.8] : [-4.6, 0.6])) c.fillRect(x - (s.three ? 1.1 : 1.5), -ry, s.three ? 2.2 : 3, ry * 2 + 2);
      if (fine) { oval(c, -1, -2.6, rx * 0.7, 1.3); ink(c, 'rgba(255,255,255,0.22)', 0); }
      c.restore();
      oval(c, 0, 1, rx, ry); c.strokeStyle = INK; c.lineWidth = 1; c.stroke();
      if (fine && !s.fold && !item) for (const x of [-4, -1, 2.4]) line(c, [[x, 6.4], [x + 0.8, 8.4]], INK, 1.1);
      if (s.arm) s.arm(c);
      c.translate(hx, hy); c.rotate(s.tilt || 0);
      if (fine) for (const [x0, y0, x1, y1] of [[4, -3.4, 10, -7], [5.2, -2.2, 12, -3]]) { curve(c, x0, y0, x0 + 1.6, y1, x1, y1, INK, 0.9); oval(c, x1, y1, 0.8, 0.8); ink(c, INK, 0); }
      oval(c, 0, 0, HEAD, HEAD); ink(c, fine ? SKIN : INK, 1);
      face(c, s, fine, blink);
      c.translate(0, s.hat[0] === 'hard' ? -0.4 : -0.8);
      HATS[s.hat[0]](c, HEAD, s.hat[1], fine);
    }
    const bodySprite = (key, k, fine, blink, item) => part(`b${key}${fine ? 1 : 0}${blink ? 1 : 0}${item ? 1 : 0}`, k, -17, -21, 47, 43, (c) => body(c, CAST[key], fine, blink, item));

    // ---------- what they hold; each turns about its own grip ----------
    const TOOLS = {
      pencil,
      stack: (c) => [[NAVY, 22], [HONEY, 18], [ROSE, 21]].forEach(([col, w], i) => flatBook(c, i % 2 ? -1 : 0.6, 14.4 - i * 4.8, w, 4.8, col, i % 2)),
      pad: (c) => { poly(c, [[-9.6, -4], [7.6, -4], [10, 5], [-12, 5]]); ink(c, '#fffaf0', 1); poly(c, [[-9.6, -4], [7.6, -4], [8.2, -1.8], [-10.2, -1.8]]); ink(c, GREEN, 0.9); line(c, [[-8.6, 1], [-1, 1]], NAVY, 1); line(c, [[-9.2, 3.2], [-4, 3.2]], NAVY, 1); },
      open: (c, fine) => openBook(c, 0, 0, 11, RED, fine),
      bulb: (c) => { hex(c, 0, -6, 4.6, Math.PI / 6); ink(c, '#b9a878', 1); box(c, -1.9, -2, 3.8, 3, 0.6); ink(c, STEEL, 0.8); },
      bulbOn: (c) => { hex(c, 0, -6, 4.6, Math.PI / 6); ink(c, '#fff0a0', 1); box(c, -1.9, -2, 3.8, 3, 0.6); ink(c, STEEL, 0.8); for (let i = 0; i < 6; i++) { const a = Math.PI * (0.9 + i * 0.24); line(c, [[Math.cos(a) * 6.6, -6 + Math.sin(a) * 6.6], [Math.cos(a) * 8.6, -6 + Math.sin(a) * 8.6]], '#ffe48a', 1.2); } },
      lens: (c) => { line(c, [[0, 1.6], [0, -2]], INK, 3); line(c, [[0, 1.4], [0, -2]], '#b57a3c', 1.5); oval(c, 0, -6, 4.2, 4.2); ink(c, '#cfe9ee', 2.4); oval(c, 0, -6, 4.2, 4.2); pen(c, HONEY, 1.1); },
      hammer: (c) => { box(c, -1, -9, 2, 11, 0.6); ink(c, '#b57a3c', 0.8); box(c, -4, -12.6, 8, 4.2, 0.7); ink(c, STEEL, 0.9); },
      wrench: (c) => { c.beginPath(); c.moveTo(-1.2, 2); c.lineTo(-1.2, -6); c.arc(0, -8.4, 3, 2.1, Math.PI * 1.5 - 0.45); c.lineTo(-1, -8); c.lineTo(1, -8); c.lineTo(1.2, -11); c.arc(0, -8.4, 3, -Math.PI / 2 + 0.45, 1.05); c.lineTo(1.2, 2); c.closePath(); ink(c, STEEL, 0.9); },
      petal: (c) => { oval(c, 3.6, -2.4, 6.4, 3.8, -0.5); ink(c, PETAL, 1); curve(c, -0.4, -0.4, 3, -3.4, 7, -4.4, ROSE, 0.9); },
      brush: (c) => { box(c, -0.9, -6, 1.8, 8, 0.6); ink(c, '#b57a3c', 0.8); c.beginPath(); c.rect(-1.9, -8, 3.8, 2.2); ink(c, STEEL, 0.8); c.beginPath(); c.moveTo(-2, -8); c.quadraticCurveTo(-2.4, -11, 0.4, -13); c.quadraticCurveTo(2.6, -10.6, 2, -8); c.closePath(); ink(c, ROSE, 0.8); },
    };
    const tool = (name, k, fine) => part(`t${name}${fine ? 1 : 0}`, k, -16, -18, 32, 34, (c) => TOOLS[name](c, fine));

    // ---------- things being built: parts in order, so progress is how many of them are solid ----------
    const P = (fill, path, extra) => ({ fill, path, extra });
    const BUILDS = {
      house() {
        const a = [P(WOOD, (c) => box(c, -17, -3, 34, 3, 1))], r = 4.6, dx = r * Math.sqrt(3), tint = [WAX, '#f7cd6c', '#ffd98a', '#f2bf55'];
        for (let j = 0; j < 2; j++) for (let i = 0; i < 3 + j; i++) {
          const x = (i - 1 - j / 2) * dx, y = -7.5 - j * r * 1.5;
          if (!j && i === 1) a.push(P('#a5602c', (c) => { c.beginPath(); c.moveTo(-3.2, -3); c.lineTo(-3.2, -8.6); c.arc(0, -8.6, 3.2, Math.PI, 0); c.lineTo(3.2, -3); c.closePath(); }));
          else a.push(P(tint[(i + j * 2) % 4], (c) => hex(c, x, y, r, Math.PI / 6), j ? null : (c) => { hex(c, x, y, 1.8, Math.PI / 6); ink(c, GLASS, 0.6); }));
        }
        for (const s of [-1, 1]) a.push(P(s < 0 ? RED : '#db6a50', (c) => poly(c, [[19 * s, -17.4], [0, -31], [0, -17.4]]), s < 0 ? null : (c) => { hex(c, 0, -21.6, 2.6); ink(c, GLASS, 0.8); }));
        a.push(P('#ffd24a', (c) => poly(c, [[0, -31], [0, -38], [7, -35.8], [0, -33.6]])));
        return a;
      },
      rocket: () => [
        P(WOOD, (c) => box(c, -14, -3, 28, 3, 1)),
        ...[-1, 1].map((s) => P(RED, (c) => { c.beginPath(); c.moveTo(6 * s, -15); c.quadraticCurveTo(13 * s, -11, 12.4 * s, -3.4); c.lineTo(5.6 * s, -7); c.closePath(); })),
        P(WAX, (c) => poly(c, [[-5.6, -5.4], [-7.3, -13], [7.3, -13], [5.6, -5.4]])),
        P(INK, (c) => poly(c, [[-7.3, -13], [-7.7, -17], [7.7, -17], [7.3, -13]])),
        P(WAX, (c) => poly(c, [[-7.7, -17], [-6.6, -27], [6.6, -27], [7.7, -17]]), (c) => { oval(c, 0, -22, 3.1, 3.1); ink(c, GLASS, 1); }),
        P(INK, (c) => poly(c, [[-6.6, -27], [-5.4, -30], [5.4, -30], [6.6, -27]])),
        P('#f2a33a', (c) => { c.beginPath(); c.moveTo(-5.4, -30); c.quadraticCurveTo(-3.6, -36, 0, -38.6); c.quadraticCurveTo(3.6, -36, 5.4, -30); c.closePath(); }),
        P(INK, (c) => { c.beginPath(); c.arc(-4.4, -42, 1.3, 0, TAU); c.moveTo(5.7, -42); c.arc(4.4, -42, 1.3, 0, TAU); }),
      ],
      mill() {
        const a = [P(GREEN, (c) => oval(c, 0, -1.2, 15, 2.6)),
          P('#f4e2b8', (c) => poly(c, [[-7, -2], [7, -2], [5.6, -12], [-5.6, -12]]), (c) => { c.beginPath(); c.moveTo(-2, -2.2); c.lineTo(-2, -6); c.arc(0, -6, 2, Math.PI, 0); c.lineTo(2, -2.2); c.closePath(); ink(c, '#a5602c', 0.7); }),
          P(WAX, (c) => poly(c, [[-5.6, -12], [5.6, -12], [4.4, -21], [-4.4, -21]])),
          P(TEAL, (c) => { c.beginPath(); c.moveTo(-5.6, -21); c.quadraticCurveTo(-4.6, -29.4, 0, -29.6); c.quadraticCurveTo(4.6, -29.4, 5.6, -21); c.closePath(); }),
          P(HONEY, (c) => oval(c, 0, -24, 2.7, 2.7))];
        for (let i = 0; i < 6; i++) { const t = Math.PI / 3 * i + 1.9; a.push(P(i % 2 ? PETAL : '#fbd3d0', (c) => oval(c, Math.cos(t) * 8.2, -24 + Math.sin(t) * 8.2, 5.6, 3.3, t))); }
        return a;
      },
      boat: () => [
        P('#9a632f', (c) => { c.beginPath(); c.moveTo(-16, -9); c.quadraticCurveTo(-12, 0, -5, 0); c.lineTo(6, 0); c.quadraticCurveTo(13, 0, 17, -10); c.quadraticCurveTo(0, -6.6, -16, -9); c.closePath(); }),
        P(HONEY, (c) => poly(c, [[-12.8, -5.4], [0, -3.8], [14, -6], [12.8, -3.8], [0, -1.9], [-11.4, -3.6]])),
        P('#b57a3c', (c) => box(c, -1, -36, 2, 28.4, 0.8)),
        P(PETAL, (c) => { c.beginPath(); c.moveTo(-1.6, -30); c.bezierCurveTo(-13, -26, -14, -15, -1.6, -11); c.closePath(); }, (c) => curve(c, -2.4, -13, -7, -18, -7.6, -23, ROSE, 0.8)),
        P('#fbd3d0', (c) => { c.beginPath(); c.moveTo(1.6, -33); c.bezierCurveTo(17, -29, 18, -16, 1.6, -11); c.closePath(); }, (c) => curve(c, 2.4, -13, 8, -19, 9, -26, ROSE, 0.8)),
        P('#ffd24a', (c) => poly(c, [[0, -36], [0, -41], [-7.5, -39], [0, -36.6]])),
      ],
    };
    const PARTS = Object.fromEntries(Object.entries(BUILDS).map(([k, f]) => [k, f()]));
    // The standing books of a shelf cell, in the order they arrive: two rows, each cell in its own colors.
    function shelf(seed) {
      const out = [], r = rng(seed);
      for (const [y, a, n] of [[FLOOR, -32, 9], [FLOOR - 17, -38.5, 11]]) for (let i = 0; i < n; i++) out.push([a + i * 7.05, y, 13 + [0, 2, 1, -1][Math.floor(r() * 4)], TINTS[(seed + i * 3 + (n > 9 ? 1 : 0)) % 8], Math.floor(r() * 3)]);
      return out;
    }
    const PILE = 7, THICK = 4.2;
    const total = (s) => (s.kind === 'build' ? PARTS[CAST[s.look].build].length : s.pile ? PILE : 20);
    // The cell behind the bee: its back wall, what has been gathered or built so far, and the floor for the name.
    function room(c, s, n, fine, day) {
      const bp = s.kind === 'build', r = R - 3, g = c.createLinearGradient(0, -R, 0, R);
      const tones = bp ? (day ? ['#d3e8ef', '#b2d3e0'] : ['#29475c', '#1d3548']) : day ? ['#fff3d2', '#f1dba6'] : ['#4a3720', '#35260f'];
      g.addColorStop(0, tones[0]); g.addColorStop(1, tones[1]);
      hex(c, 0, 0, r); c.save(); c.clip();
      c.fillStyle = g; c.fillRect(-R, -R, 2 * R, 2 * R);
      if (bp) {
        c.strokeStyle = day ? 'rgba(40,100,130,0.13)' : 'rgba(170,215,235,0.12)'; c.lineWidth = 0.7;
        for (let q = -5; q <= 5; q++) for (let j = -4; j <= 4; j++) { hex(c, q * 9.9, (j + (q & 1) / 2) * 11.43, 6.2); c.stroke(); }
        const parts = PARTS[CAST[s.look].build];
        c.save(); c.translate(-17, FLOOR); c.scale(0.98, 0.98);
        c.setLineDash([1.8, 1.8]); c.strokeStyle = day ? 'rgba(38,92,122,0.8)' : 'rgba(205,236,248,0.85)'; c.lineWidth = 1;
        for (const p of parts.slice(n)) { p.path(c); c.stroke(); }
        c.setLineDash([]);
        for (const p of parts.slice(0, n)) { p.path(c); ink(c, p.fill, 0.95); if (p.extra) p.extra(c); }
        c.restore();
      } else if (s.pile) {
        for (let i = 0; i < n; i++) flatBook(c, [0, 2.4, -2, 1.4, -1.6, 1, -0.6][(i + s.seed) % 7], FLOOR - i * THICK, [47, 40, 44, 37, 41, 35, 39][i], THICK, TINTS[(i * 3 + s.seed) % 8], (i + s.seed) % 2);
      } else {
        const all = shelf(s.seed);
        if (n > 9) { c.beginPath(); c.rect(-R, FLOOR - 17, 2 * R, 1.8); ink(c, '#c79a4a', 0.6); }
        all.slice(0, n).forEach(([x, y, h, col, deco]) => upBook(c, x, y, 7, h, col, deco, fine));
      }
      c.fillStyle = bp ? '#d8b072' : '#a8742f'; c.fillRect(-R, FLOOR, 2 * R, R);
      c.fillStyle = bp ? '#efcf96' : '#c99548'; c.fillRect(-R, FLOOR, 2 * R, 1.6);
      line(c, [[-R, FLOOR], [R, FLOOR]], INK, 0.8);
      c.restore();
    }
    const roomSprite = (s, k, n, fine, day) => sprite(`cxr${s.seed}${s.look}${n}${fine ? 1 : 0}${day ? 1 : 0}`, k, 2 * R, 2 * R, R, R, (c) => room(c, s, n, fine, day));

    const wave = (x) => 0.5 - 0.5 * Math.cos(Math.PI * Math.max(0, Math.min(1, x)));
    const cycle = (time, period, ph) => { const u = time / period + ph; return u - Math.floor(u); };
    function wings(c, b, k, t, time, w, fold) {
      const s = part('w', k, -5, -11.6, 10, 13, (g) => { oval(g, 0, -5, 4, 6); ink(g, '#fffdf8', 0.8, '#8d7a58'); });
      for (const [x, a, rate, ph] of [[-3, -20, t.flapA, 0], [1.6, -4, t.flapB, 1.3]]) {
        const fl = fold ? 0.8 : 0.62 + 0.38 * Math.sin(time * Math.PI / rate + ph);
        c.globalAlpha = 0.85; stamp(c, mS(mR(mT(b, x, -2), (a + t.wingTilt * 0.5 - (fold ? 16 : 0)) * Math.PI / 180), w, w * fl), s);
      }
      c.globalAlpha = 1;
    }
    // The job each bee is busy with. `b` is the bee's own matrix, `cm` the cell's, (x, y) the bee's place in the cell.
    const ACTS = {
      // Reads, and turns a page now and then.
      A1(c, b, cm, k, fine, time, s) {
        const m = mT(b, 5, 14); stamp(c, m, tool('open', k, fine));
        const u = cycle(time, 4.6 + s.t.fx1, s.ph) * 7;
        if (u < 1) { const a = Math.PI * wave(u), x = 11 * Math.cos(a), y = -3 - 6 * Math.sin(a); put(c, m); c.beginPath(); c.moveTo(0, -2.2); c.lineTo(x, y); c.lineTo(x * 1.1, y + 6.8); c.lineTo(0, 5); c.closePath(); ink(c, '#fffdf4', 0.8); }
      },
      // Sleeps on the pile; three Zs drift up.
      A2(c, b, cm, k, fine, time, s, x, y) {
        c.lineWidth = 1.5; c.lineCap = 'round'; c.lineJoin = 'round'; c.strokeStyle = H.colors.day ? '#8a5a2c' : '#ffe9b4';
        for (let i = 0; i < 3; i++) {
          const u = cycle(time, 4.4 + s.t.fy1, s.ph + i / 3), z = 1.3 + 1.5 * u;
          put(c, mT(cm, x + s.dir * (15 + 5 * u + 1.6 * Math.sin(u * 7)), y - 10 - 15 * u));
          c.globalAlpha = Math.min(1, u * 5, (1 - u) * 3);
          c.beginPath(); c.moveTo(-z, -z); c.lineTo(z, -z); c.lineTo(-z, z); c.lineTo(z, z); c.stroke();
        }
        c.globalAlpha = 1;
      },
      // Writes a line, lifts the pencil, thinks, writes on.
      A3(c, b, cm, k, fine, time, s) {
        stamp(c, mT(b, 9, 14), tool('pad', k, fine));
        const u = cycle(time, 3.4 + s.t.fx1, s.ph), w = Math.min(1, u / 0.7), up = u > 0.7 ? Math.sin((u - 0.7) / 0.3 * Math.PI) : 0;
        stamp(c, mR(mT(b, (u > 0.7 ? 13 - 8 * wave((u - 0.7) / 0.3) : 5 + 8 * w), 15.6 - 5 * up + (up ? 0 : 0.7 * Math.sin(time * 17 + s.ph))), -1 + 0.1 * Math.sin(time * 9)), tool('pencil', k, fine));
      },
      // Hauls a stack that swings a little behind; a drop of sweat.
      A4(c, b, cm, k, fine, time, s) {
        stamp(c, mR(mT(b, 1, 6.4 + 0.7 * Math.sin(time * 2.3 + s.ph)), 0.06 * Math.sin(time * 1.7 + s.ph)), tool('stack', k, fine));
        const u = cycle(time, 2.6 + s.t.fy1, s.ph) * 2;
        if (u < 1) { put(c, mT(b, 21 + u * 2, -4 + 9 * u * u)); c.globalAlpha = 1 - u * u; c.beginPath(); c.moveTo(0, -2.6); c.quadraticCurveTo(2.2, 1, 0, 1.4); c.quadraticCurveTo(-2.2, 1, 0, -2.6); c.fillStyle = '#7fcbe0'; c.fill(); c.globalAlpha = 1; }
      },
      // An idea: the bulb goes on for a moment.
      A5(c, b, cm, k, fine, time, s) {
        const u = cycle(time, 5.4 + s.t.fx1 * 1.5, s.ph), on = u < 0.42 && !(u > 0.03 && u < 0.05), pop = u < 0.42 ? Math.sin(Math.min(1, u / 0.08) * Math.PI) * 0.18 : 0;
        const m = mT(b, 23.4, 1); stamp(c, mS(m, 1 + pop, 1 + pop), tool(on ? 'bulbOn' : 'bulb', k, fine));
      },
      // Looks a detail over; the lens catches the light.
      A6(c, b, cm, k, fine, time, s) {
        const m = mR(mT(b, 21 + 1.2 * Math.sin(time * 0.9 + s.ph), 8.4 + 0.9 * Math.sin(time * 1.3 + s.ph)), 0.3 + 0.13 * Math.sin(time * 0.7 + s.ph));
        stamp(c, m, tool('lens', k, fine));
        const u = cycle(time, 3.8 + s.t.fy1, s.ph) * 6;
        if (u < 1) { put(c, m); c.globalAlpha = Math.sin(u * Math.PI); line(c, [[-2.6 + 3 * u, -4.4], [0.2 + 3 * u, -8]], '#ffffff', 1.3); c.globalAlpha = 1; }
      },
      // Two or three taps, then a look at the work.
      B1(c, b, cm, k, fine, time, s) {
        const u = cycle(time, 2.6 + s.t.fx1 * 0.6, s.ph), taps = u < 0.6 ? (u / 0.6) * 3 % 1 : 0, hit = taps < 0.35 ? taps / 0.35 : 1 - (taps - 0.35) / 0.65;
        const m = mT(b, 17, 4); stamp(c, mR(m, 0.3 + 0.6 * wave(hit)), tool('hammer', k, fine));
        if (u < 0.6 && taps > 0.3 && taps < 0.55) { put(c, m); line(c, [[12.4, -11], [14.4, -13.4]], '#ffe48a', 1.2); line(c, [[13.6, -7.4], [16.4, -7.8]], '#ffe48a', 1.2); }
      },
      B2(c, b, cm, k, fine, time, s) {
        const u = cycle(time, 2.2 + s.t.fx1 * 0.5, s.ph);
        stamp(c, mR(mT(b, 17, 5), 1.05 - 0.6 * (u < 0.6 ? wave(u / 0.6) : 1 - wave((u - 0.6) / 0.4))), tool('wrench', k, fine));
      },
      B3(c, b, cm, k, fine, time, s) { stamp(c, mR(mT(b, 19.4, 5.4), 0.16 * Math.sin(time * 1.6 + s.ph) + 0.06 * Math.sin(time * 3.7)), tool('petal', k, fine)); },
      B4(c, b, cm, k, fine, time, s) { stamp(c, mR(mT(b, 17, 4.6 + 1.4 * Math.sin(time * 2.4 + s.ph)), 0.75 + 0.3 * Math.sin(time * 2.4 + s.ph + 0.8)), tool('brush', k, fine)); },
    };
    // The app has a picture of every bee (art/motes.webp: a row of 16 frames each); the web page has none and draws them.
    const ROWS = ['A1', 'A2', 'A3', 'A4', 'A5', 'A6', 'B1', 'B2', 'B3', 'B4'], HELPER = { C1: 'A3', C2: 'A6', C3: 'A4', D1: 'B1', D2: 'B2', D3: 'B4' };
    let sheet = null;
    function motes() {
      if (!app) return false;
      if (!sheet) { sheet = new Image(); sheet.src = '/art/motes.webp'; }
      return sheet.complete && sheet.naturalWidth > 0;
    }
    function mote(c, b, look, time, ph) {
      const h = 31, w = h * 150 / 96, i = Math.floor((time + ph) * 12) % 16;
      put(c, b); c.imageSmoothingQuality = 'high';
      c.drawImage(sheet, i * 150, ROWS.indexOf(look) * 96, 150, 96, -w * 0.44, -h * 0.62, w, h);
    }
    // A helper carries something in, hands it over and goes back for more, inside the cell.
    function helper(c, cm, s, i, time, fine, k0) {
      const key = s.helpers[i], P0 = 5.6 + ((s.seed >>> (4 + i * 6)) % 100) / 40, u = cycle(time, P0, s.ph * 0.37 + i * 0.47), bp = s.kind === 'build';
      const [x0, y0, x1, y1] = bp ? (i ? [4, -28, -14, -20] : [27, 9, 1, 7]) : i ? [-s.dir * 27, -13, -s.dir * 17, -22] : [-s.dir * 28, 7, -s.dir * 12, 8];
      const go = u < 0.42 ? wave(u / 0.42) : u < 0.52 ? 1 : u < 0.92 ? 1 - wave((u - 0.52) / 0.4) : 0, back = u >= 0.5 && u < 0.94;
      const x = x0 + (x1 - x0) * go, y = y0 + (y1 - y0) * go - 5 * Math.sin(Math.PI * go) + 1.2 * Math.sin(time * 2.9 + s.ph + i * 2);
      const size = motes() ? 0.5 : 0.66, b = mS(mT(cm, x, y), (x1 > x0 ? 1 : -1) * (back ? -1 : 1) * size, size), k = k0 * size;
      if (motes()) { const own = HELPER[key]; mote(c, b, own !== s.look ? own : s.kind === 'build' ? 'B3' : 'A1', time, s.ph + i * 0.7); return; }
      wings(c, b, k, s.t, time + i * 0.031 + 0.017, 1, false);
      stamp(c, b, bodySprite(key, k, fine, false, !back));
    }
    return function drawCodex(c, m, cell, now, clock) {
      const s = cell.cx, t = s.t, col = H.colors, bp = s.kind === 'build';
      const time = still.matches ? s.ph * 3 : clock;
      let hv = H.hoverT.get(cell.k) || 0;
      hv += ((H.hover === cell.k ? 1 : 0) - hv) * 0.22;
      H.hoverT.set(cell.k, hv);
      const sc = 1 + 0.07 * hv - (H.pressed === cell.k ? 0.07 : 0);
      const cm = mS(mT(m, cell.x, cell.y - 4 * hv), sc, sc), k = pxScale(cm), fine = k >= 1.7;
      // No progress to read from a job: half full after 3 minutes, then slower and slower, never above 88%.
      const all = total(s), n = Math.max(1, Math.min(all - 1, Math.floor(all * 0.88 * (1 - Math.exp(-Math.max(0, now - s.since) / 214000)) + 0.5)));
      if (n !== s.n) { s.at = s.n < 0 || still.matches ? 0 : clock; s.was = s.n; s.n = n; }
      const fresh = s.at ? Math.min(1, (clock - s.at) / 0.7) : 1;
      if (fresh < 1) { stamp(c, cm, roomSprite(s, k, s.was, fine, col.day)); c.globalAlpha = wave(fresh); }
      stamp(c, cm, roomSprite(s, k, n, fine, col.day));
      c.globalAlpha = 1;
      // The same wall as a working session's cell: it grows and settles, never quite closed.
      const r = R - 4, per = 6 * r, start = (s.ph % 1) * per;
      stamp(c, cm, sprite(`d${col.line}${r}`, k, 2 * r + 4, 2 * r + 4, r + 2, r + 2, (g) => {
        g.lineJoin = 'round'; hexCtx(g, 0, 0, r); g.setLineDash([3, 4]); g.strokeStyle = col.line; g.lineWidth = 1.4; g.stroke();
      }));
      put(c, cm);
      hexArc(c, r, start, Math.min(per, start + per * (0.75 + 0.2 * (0.6 * Math.sin(time * t.buildA + s.ph) + 0.4 * Math.sin(time * t.buildB + s.ph * 2.3)))));
      c.lineJoin = 'round'; c.strokeStyle = col.honey; c.lineWidth = 3; c.stroke();
      const lab = label(cell.name, H.mt > 0.5 ? 1.3 : 1);
      c.drawImage(lab.cv, -lab.w / 2, FLOOR + 13 - lab.base, lab.w, lab.h);
      // The bee: on its pile, over its shelf or beside its build, with a small calm sway.
      const pics = motes(), nap = s.look === 'A2', [wx, wy] = beeAt(t, time * 0.6, s.ph), size = pics ? 1 : bp ? 1.08 : s.pile ? 1.08 : 1.14;
      const low = pics ? 9.5 : s.look === 'A4' ? 17 : nap ? 7.4 : 9.4;
      const home = bp ? -9 : s.pile ? FLOOR - n * THICK - low * size : pics ? -8 : s.look === 'A4' ? -10 : s.look === 'A1' || s.look === 'A3' ? -9.4 : -7;
      s.top = s.top == null || still.matches ? home : s.top + (home - s.top) * 0.08;
      const x = (bp ? 17 : (s.look === 'A5' || s.look === 'A6' ? -8 : -4) * s.dir) + (nap ? 0 : wx * (bp ? 0.12 : 0.2)), y = Math.max(-21, s.top) + (nap ? 0.4 * Math.sin(time * 1.5 + s.ph) : wy * 0.2);
      if (s.subs > 1) helper(c, cm, s, 1, time, fine, k);
      const b = mR(mS(mT(cm, x, y), s.dir * size, size * (nap ? 1 + 0.02 * Math.sin(time * 1.5 + s.ph) : 1)), nap ? 0 : 0.035 * Math.sin(time * t.fy1 + s.ph)), bk = k * size;
      if (pics) mote(c, b, s.look, time, s.ph);
      else { wings(c, b, bk, t, time, 1, nap); stamp(c, b, bodySprite(s.look, bk, fine, !nap && cycle(time, 3.7 + t.fx2, s.ph) < 0.035, false)); }
      if (!pics || nap) ACTS[s.look](c, b, cm, bk, fine, time, s, x, y);
      if (s.subs) helper(c, cm, s, 0, time, fine, k);
    };
  })();

  if (document.fonts) document.fonts.addEventListener('loadingdone', () => { labels.clear(); sprites.clear(); });
  // covered: the app found the window fully hidden behind others (no frames, no rebuilds until it shows again).
  let frameTimer = 0, rafId = 0, outOfView = false, covered = false, staleWhileCovered = false;
  function wakeHive() { if (!frameTimer && !rafId) rafId = requestAnimationFrame(frame); }
  function later(ms) { frameTimer = setTimeout(() => { frameTimer = 0; rafId = requestAnimationFrame(frame); }, ms); }
  // A tall window pins the hive: the Hive page's banner turns compact once you scroll (board.css).
  const tall = matchMedia('(min-height: 700px)');
  let scrolledDown = false;
  addEventListener('scroll', () => {
    if (outOfView && frameTimer) { clearTimeout(frameTimer); frameTimer = 0; wakeHive(); }
    const down = scrollY > 12;
    if (down === scrolledDown) return;
    scrolledDown = down;
    document.documentElement.classList.toggle('scrolled', down);
    const h = $('hero');
    if (h && tall.matches && shownView === 'home') {
      h.classList.toggle('mini', down); h.classList.toggle('held', down);
      layoutHive();
      clearTimeout(frameTimer); frameTimer = 0; wakeHive();
    }
  }, { passive: true });
  tall.addEventListener('change', () => render(false));
  // The compact banner: the open sessions' cells side by side under the text, as large as the strip allows.
  const ROW = 2 * R + 12, ROW_H = Math.sqrt(3) * R + 8;
  // Each cell's place on screen (pixels) and scale, eased from the honeycomb (e 0) to the row (e 1).
  function placeCells(e) {
    const n = Math.max(1, H.cells.length);
    const fit = (rows) => Math.min(1, (map.miniH - map.rowTop - 8) / (rows * ROW_H), (map.w - 36) / (Math.ceil(n / rows) * ROW));
    // Codex cells can make the row long: two rows when that gives larger cells.
    const rows = nerds.size && fit(2) > fit(1) ? 2 : 1, per = Math.ceil(n / rows), rs = fit(rows);
    H.labelK = map.dpr * Math.max(map.full * map.zoomTo, rs);
    return H.cells.map((cell, i) => {
      const fx = map.ox + cell.x * map.s, fy = map.oy + cell.y * map.s;
      const row = Math.floor(i / per), count = row < rows - 1 ? per : n - per * row;
      const rx = map.w / 2 + (i % per - (count - 1) / 2) * ROW * rs, ry = map.rowTop + (row * ROW_H + ROW_H / 2 + 2) * rs;
      return { cell, px: fx + (rx - fx) * e, py: fy + (ry - fy) * e, s: map.s + (rs - map.s) * e };
    });
  }
  function frame(nowMs) {
    const t0 = performance.now();
    drawFrame(nowMs);
    perf.draw += performance.now() - t0;
  }
  function drawFrame(nowMs) {
    rafId = 0;
    const cv = $('hivecv');
    if (!cv || document.hidden || covered || !map.w) return;
    perf.frames++;
    // Scrolled out of sight: no drawing, just a look twice a second (scrolling back wakes it at once).
    const r = cv.getBoundingClientRect();
    outOfView = r.bottom <= 0 || r.top >= innerHeight;
    if (outOfView) { later(500); return; }
    const now = Date.now(), time = nowMs / 1000;
    if (!H.colors) H.colors = cssColors();
    // Full <-> compact: H.mt runs 0..1 over 400 ms with the banner's own height change (board.css).
    const goal = H.mini ? 1 : 0;
    if (H.mt !== goal) {
      const step = Math.min(64, nowMs - (H.mtAt || nowMs)) / 400 || 1 / 24;
      H.mt = goal > H.mt ? Math.min(1, H.mt + step) : Math.max(0, H.mt - step);
    }
    H.mtAt = nowMs;
    const e = 1 - Math.pow(1 - H.mt, 4);
    // Codex cells coming or going: the hive zooms, and a cell that had to move glides to its new place.
    const zooming = map.zoom !== map.zoomTo;
    if (zooming) {
      map.zoom += (map.zoomTo - map.zoom) * 0.16;
      if (Math.abs(map.zoomTo - map.zoom) < 0.004) map.zoom = map.zoomTo;
      placeHive(); H.bg = null;
    }
    for (const n of nerds.values()) if (n.k) { const [x, y] = slotXY(n.k); n.x += (x - n.x) * 0.16; n.y += (y - n.y) * 0.16; }
    H.drawn = placeCells(e);
    if (!H.bg) drawBackground(cv);
    const c = cv.getContext('2d');
    c.setTransform(1, 0, 0, 1, 0, 0);
    // Full banner: the comb replaces last frame in one copy; compact: clear, then the comb fading out.
    if (e === 0) { c.globalCompositeOperation = 'copy'; c.drawImage(H.bg, 0, 0); c.globalCompositeOperation = 'source-over'; }
    else { c.clearRect(0, 0, cv.width, cv.height); if (e < 1) { c.globalAlpha = 1 - e; c.drawImage(H.bg, 0, 0); c.globalAlpha = 1; } }
    H.flights = H.flights.filter((f) => now < f.t0 + f.dur);
    H.away = [];
    if (e === 0) {
      const m = [map.dpr * map.s, 0, 0, map.dpr * map.s, map.dpr * map.ox, map.dpr * map.oy];
      for (const cell of H.cells) (cell.cx ? drawCodex : drawCell)(c, m, cell, now, time);
      // Foraging workers fly over every cell, so they are drawn after all of them.
      for (const [st2, w] of H.away) drawBee(c, m, st2, w.x, w.y, time, 0.62, w.dir, false, w.pollen);
      drawFlights(c, m, now, time);
    } else {
      for (const d of H.drawn) (d.cell.cx ? drawCodex : drawCell)(c, [map.dpr * d.s, 0, 0, map.dpr * d.s, map.dpr * d.px, map.dpr * d.py], { ...d.cell, x: 0, y: 0 }, now, time);
    }
    if (H.mt !== goal || zooming) { rafId = requestAnimationFrame(frame); return; }
    // Frame budget: 30 a second while you use the widget or bees work or fly, focused or not; 15 when calm.
    const lively = H.cells.some((x) => x.key === 'busy' || x.subs.length) || H.flights.length;
    const fps = document.hasFocus() || H.hover || lively ? 30 : 15;
    // Frames on an even clock: each is due one interval after the last one was due (reset after a stall), and the
    // timer wakes a little early so the screen refresh it waits for lands on time.
    const iv = 1000 / fps;
    H.due = H.due && nowMs - H.due < iv ? H.due + iv : nowMs + iv;
    later(Math.max(0, H.due - performance.now() - 4));
  }
  document.addEventListener('visibilitychange', () => { if (!document.hidden) wakeHive(); });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', () => { H.colors = null; H.bg = null; });
  // Pointer: hover lifts a cell, click brings its session's window to the front.
  function cellUnder(e) {
    const cv = $('hivecv'), rc = cv.getBoundingClientRect();
    const x = e.clientX - rc.left, y = e.clientY - rc.top;
    let best = null, bd = Infinity;
    for (const d of H.drawn || []) {
      const dist = Math.hypot(x - d.px, y - d.py);
      if (dist < R * 0.9 * d.s && dist < bd) { bd = dist; best = d.cell; }
    }
    return best;
  }
  view.addEventListener('pointermove', (e) => {
    if (e.target.id !== 'hivecv') return;
    const cell = cellUnder(e);
    const k = cell ? cell.k : null;
    if (k !== H.hover) {
      H.hover = k;
      e.target.style.cursor = cell && (cell.pid || cell.cx) ? 'pointer' : '';
      e.target.title = cell ? (cell.cx ? codexTitle(cell) : cell.title) : '';
      wakeHive();
    }
  });
  view.addEventListener('pointerleave', () => { H.hover = null; }, true);
  view.addEventListener('click', (e) => {
    if (e.target.id !== 'hivecv') return;
    const cell = cellUnder(e);
    if (cell && cell.cx) { location.hash = '#queue'; return; }
    if (!cell || !cell.pid || !app) return;
    H.pressed = cell.k;
    setTimeout(() => { H.pressed = null; }, 160);
    post('focus:' + cell.pid + '|' + (cell.hint || '') + '|' + (cell.sname || ''));
  });
  function hero(st, mode) {
    const hr = new Date().getHours();
    const greet = hr < 5 ? 'The hive never sleeps' : hr < 12 ? 'Good morning' : hr < 17 ? 'Good afternoon' : hr < 22 ? 'Good evening' : 'Good night';
    const parts = [`<b>${st.running.length}</b> session${st.running.length === 1 ? '' : 's'} open`];
    if (st.busy.length) parts.push(`<b>${st.busy.length}</b> working`);
    if (st.asks.length) parts.push(`<b>${st.asks.length}</b> asking you`);
    if (st.ready.length) parts.push(`<b>${st.ready.length}</b> ready for you`);
    const subCount = st.running.reduce((n, s) => n + (s.subagents || []).length, 0);
    if (subCount) parts.push(`<b>${subCount}</b> sub-agent${subCount === 1 ? '' : 's'}`);
    { const n = new Set(st.agents.map((a) => a.kind)).size; if (n) parts.push(`<b>${n}</b> other agent${n === 1 ? '' : 's'}`); }
    const done = Object.values(hive.cells).filter((c) => !c.sid).length;
    if (done) parts.push(`<b>${done}</b> cell${done === 1 ? '' : 's'} finished`);
    const short = [`<b>${st.running.length}</b> open`];
    if (st.busy.length) short.push(`<b>${st.busy.length}</b> working`);
    if (st.asks.length) short.push(`<b>${st.asks.length}</b> asking`);
    if (st.ready.length) short.push(`<b>${st.ready.length}</b> ready`);
    return `<section class="hero${mode ? ' ' + mode : ''}" data-key="hero" id="hero">${hiveLayers(st)}
      <div class="hello full"><h1>${greet}</h1><p>${esc(new Date().toLocaleDateString('en-US', { weekday: 'long', month: 'long', day: 'numeric' }))}</p><p>${parts.join(' · ')}</p></div>
      <div class="hello strip" aria-hidden="true"><h1>${greet}</h1><p>${short.join(' · ')}</p></div></section>`;
  }
  // Flights: a bee moving to its new cell, and now and then a forager crossing the hive.
  function runMoves() {
    while (moves.length) {
      const m = moves.shift();
      const [x0, y0] = slotXY(m.from), [x1, y1] = slotXY(m.to);
      const r = rng(seedOf(m.id) + Date.now());
      const mid = [(x0 + x1) / 2 + (r() - 0.5) * 60, Math.min(y0, y1) - 30 - r() * 40];
      H.flights.push({ pts: [[x0, y0 - 10], mid, [x1, y1 - 10]], t0: Date.now(), dur: 1300 + r() * 500, t: traits(m.id) });
    }
    wakeHive();
  }
  let forager = 0;
  function scheduleForager() {
    clearTimeout(forager);
    forager = setTimeout(() => {
      if (!document.hidden && !covered && !H.mini && $('hivecv')) {
        const r = rng(Date.now() >>> 0);
        const fromLeft = r() < 0.5, n = 4 + Math.floor(r() * 3), pts = [];
        for (let i = 0; i <= n; i++) {
          const f = i / n;
          pts.push([fromLeft ? -40 + f * (HW + 80) : HW + 40 - f * (HW + 80), 40 + r() * 150]);
        }
        H.flights.push({ pts, t0: Date.now(), dur: 9000 + r() * 9000, t: traits('forager' + Math.floor(r() * 1e6), false) });
        wakeHive();
      }
      scheduleForager();
    }, 5000 + Math.random() * 14000);
  }

  // ---------- pieces ----------
  function sessionRow(st, s, opts) {
    opts = opts || {};
    const k = s.st.key === 'busy' ? sessionKitten(st, s) : null;
    const sub = [s.aiTitle && s.aiTitle !== sessName(s) ? s.aiTitle : '', s.where ? 'in ' + s.where : ''].filter(Boolean).join(' · ');
    const tasks = (s.tasks || []).map((t) => (t.v && t.v.frac != null
      ? etaBar(t.v, `${t.label} · ${fmt(t.secs)}`)
      : `<div class="said kit"><span class="who">running</span>${esc(t.label)}${t.secs != null ? ' · ' + esc(fmt(t.secs)) : ''}${t.quiet > 120 ? ' · no CPU for ' + esc(fmt(t.quiet)) : ''}</div>`)).join('');
    const label = s.st.label + (s.turnSecs != null ? ' · ' + fmt(s.turnSecs) : s.waitFor != null && s.waitFor > 45 ? ' · ' + fmt(s.waitFor) : '');
    const health = s.health ? `<div class="said stuckline ${s.health.level}"><span class="who">${s.health.stuck ? 'stuck?' : 'note'}</span>${esc(s.health.why)}</div>` : '';
    const can = app && s.running && s.pid;
    const subs = s.running ? s.subagents || [] : [];
    const subLines = subs.map((a) => `<div class="said sub"><span class="who">${a.background ? 'background agent' : 'sub-agent'}</span>${esc(a.description || a.type || 'agent')} · ${esc(ago(a.activity))}</div>`).join('');
    return `<div class="row ${s.st.tone}${isJust(s.id) ? ' just' : ''}${can ? ' focusable' : ''}${s.health && s.health.stuck ? ' stuck' : ''}" data-key="s-${esc(s.id)}"${can ? ` data-pid="${s.pid}" data-hint="${esc(s.project.name)}" data-sname="${esc(s.name || '')}" title="Click to bring this window to the front"` : ''}>
      ${av(s.project.name, 'sm')}
      <div class="row-main">
        <div class="row-top"><b>${esc(sessName(s))}</b>${s.st.key === 'busy' ? miniBee(s.id) : ''}${s.running ? tag(s.st.tone, label) : tag('plain', 'closed')}${subs.length ? tag('busy', subs.length + ' sub-agent' + (subs.length > 1 ? 's' : '')) : ''}${s.health && s.health.stuck ? tag(s.health.level === 'bad' ? 'bad' : 'warn', 'stuck?') : ''}<span class="when">${esc(ago(s.lastWrite))}</span></div>
        <div class="sub"><a href="${projHref(s.project)}">${esc(s.project.name)}</a>${sub ? ' · ' + esc(sub) : ''}${app && document.documentElement.classList.contains('dash') ? ` · <a href="#read/${esc(s.id)}">Read</a>` : ''}</div>
        ${health}
        ${s.turnV && s.turnV.frac != null ? etaBar(s.turnV, 'this turn ' + fmt(s.turnSecs)) : ''}
        ${tasks}
        ${subLines}
        ${codexLine(s)}
        ${k ? `<div class="said kit"><span class="who">kitten</span>${esc(k.text)}</div>${kbar(k)}` : ''}
        ${s.lastPrompt ? `<div class="said you"><span class="who">you</span>${esc(s.lastPrompt)}</div>` : ''}
        ${s.lastSaid && !opts.short ? `<div class="said"><span class="who">claude</span>${esc(s.lastSaid)}</div>` : ''}
      </div></div>`;
  }
  // The open Codex conversations paired with this session through the agents' mailbox (same project folder).
  function codexLine(s) {
    if (!app || !mailbox || !s.running) return '';
    const h = 'claude-' + String(s.id).replace(/[^a-z0-9]/gi, '').slice(0, 8);
    const cx = mailbox.peers.filter((p) => p.client === 'codex' && p.online && (p.pairs || []).includes(h));
    return cx.map((p) => `<div class="said sub"><span class="who">codex</span>${esc(p.name)} · online</div>`).join('');
  }
  const card = (key, tone, title, count, link, body, extra) =>
    `<section class="card" data-key="${key}" data-tone="${tone}"${extra || ''}><div class="card-h"><span class="dot"></span><h2>${esc(title)}</h2>${count != null ? `<span class="n">${count}</span>` : ''}${link || ''}</div>${body}</section>`;
  const rowsOr = (rows, empty) => (rows.length ? `<div class="rows">${rows.join('')}</div>` : `<div class="empty">${esc(empty)}</div>`);

  // What agents are asking: the card shows the first lines, a click opens all of it: the choices of an open question, or
  // the message that ends with one.
  const rich = (t) => esc(t).replace(/\*\*(.+?)\*\*/g, '<b>$1</b>').replace(/`([^`\n]+)`/g, '<code>$1</code>');
  const askKey = (q) => `${q.id || q.session} ${q.asked || ''} ${q.line || ''}`;
  const askBody = (q) => (q.items || []).map((i) => `<div class="ask"><p>${rich(i.question)}</p>${i.multi ? '<div class="sub">More than one can be picked</div>' : ''}
    <ul>${(i.options || []).map((o) => `<li><b>${rich(o.label)}</b>${o.description ? `<span>${rich(o.description)}</span>` : ''}</li>`).join('')}</ul></div>`).join('')
    + (q.line || q.text ? `<div class="ask">${q.line ? `<p>${rich(q.line)}</p>` : ''}${q.text ? `<div class="ask-t">${rich(q.text)}</div>` : ''}</div>` : '');
  const askTop = (q, state) => `<div class="row-top"><b>${esc(q.session)}</b>${state}<span class="when">${q.asked ? esc(ago(new Date(q.asked).toISOString())) : ''}</span></div>`;
  function questionCard(st) {
    const rows = st.questions.map((q) => {
      const s = st.running.find((x) => x.id === q.id), long = JSON.stringify([q.items, q.text]).length > 420;
      return `<div class="row bad focusable" role="button" tabindex="0" data-key="ask-${esc(askKey(q))}" data-ask="${esc(askKey(q))}" title="Click to read all of it">
        ${s ? av(s.project.name, 'sm') : ''}<div class="row-main">${askTop(q, tag('bad', 'asking you'))}<div class="${long ? 'ask-cut' : ''}">${askBody(q)}</div>${long ? '<div class="sub ask-more">Read all of it</div>' : ''}</div></div>`;
    });
    return rows.length ? `<div class="asks" data-key="asks">${card('q-asks', 'bad', 'Questions for you', rows.length, '', rowsOr(rows, ''))}</div>` : '';
  }
  // The pop-up stands outside the page, so a redraw leaves it alone; each one only checks whether its question is still open.
  let askBox = null, askOpen = null, askHtml = '';
  function syncAsk(st) {
    if (!askOpen) return;
    const q = st.questions.find((x) => askKey(x) === askOpen.key), s = q && st.running.find((x) => x.id === q.id);
    if (q) askOpen.q = q;
    const html = `${askTop(askOpen.q, q ? tag('bad', 'asking you') : tag('good', 'answered'))}<div class="ask-all" tabindex="0">${askBody(askOpen.q)}</div>
      <div class="ask-acts">${app && s && s.pid ? `<button data-pid="${s.pid}" data-hint="${esc(s.project.name)}" data-sname="${esc(s.name || '')}">Go to its window</button>` : ''}<button autofocus>Close</button></div>`;
    if (html === askHtml) return;
    const old = askBox.querySelector('.ask-all'), top = old ? old.scrollTop : 0, on = document.activeElement;
    const back = !askBox.contains(on) ? '' : on === old ? '.ask-all' : on.dataset.pid ? '[data-pid]' : '[autofocus]';
    askBox.innerHTML = askHtml = html;
    askBox.querySelector('.ask-all').scrollTop = top;
    const el = back && (askBox.querySelector(back) || askBox.querySelector('[autofocus]'));
    if (el) el.focus({ preventScroll: true });
  }
  function openAsk(key) {
    if (!askBox) {
      askBox = document.createElement('dialog');
      askBox.className = 'asking';
      document.body.appendChild(askBox);
      askBox.addEventListener('close', () => { askOpen = null; askBox.innerHTML = askHtml = ''; });
      askBox.addEventListener('click', (e) => {
        const b = e.target.closest('button');
        if (b && b.dataset.pid) post('focus:' + b.dataset.pid + '|' + b.dataset.hint + '|' + b.dataset.sname);
        // The dialog's own edge counts as the dialog too.
        const r = askBox.getBoundingClientRect(), out = e.clientX < r.left || e.clientX > r.right || e.clientY < r.top || e.clientY > r.bottom;
        if (b || out) askBox.close();
      });
    }
    const st = derive(merged()), q = st.questions.find((x) => askKey(x) === key);
    if (!q) return;
    askOpen = { key, q };
    syncAsk(st);
    askBox.showModal();
  }

  // ---------- Day chart history (asked from the app one day at a time) ----------
  let hist = null, histAt = 0, histAsked = '', histAskedAt = 0;
  function wantDay(day) {
    const want = day || '';
    const today = hist && hist.days[0] === hist.day && (!want || want === hist.day);
    const have = hist && (want ? hist.day === want : hist.day === hist.days[0]);
    if (have && !(today && Date.now() - histAt > 60000)) return;
    if (histAsked === want && Date.now() - histAskedAt < 5000) return;
    histAsked = want; histAskedAt = Date.now();
    post('history:' + want);
  }

  // ---------- Read a session (asked from the app; on this PC only) ----------
  let tr = null, trAsked = '', trAskedAt = 0;
  function wantTranscript(id) {
    const fresh = tr && tr.id === id && Date.now() - tr.at < 15000;
    if (fresh || (trAsked === id && Date.now() - trAskedAt < 5000)) return;
    trAsked = id; trAskedAt = Date.now();
    post('read:' + id);
  }

  // ---------- Agent mail (asked from the app; on this PC only) ----------
  let mailbox = null, mailAt = 0, mailAskedAt = 0;
  function wantMail() {
    if (Date.now() - mailAt < 10000 || Date.now() - mailAskedAt < 4000) return;
    mailAskedAt = Date.now();
    post('mail');
  }

  // ---------- Codex's newest pictures (asked from the app; on this PC only) ----------
  let pics = [], picsAt = 0;
  const thumbs = new Map();
  function wantPics() {
    if (Date.now() - picsAt < 20000) return;
    picsAt = Date.now();
    post('pictures');
  }
  const thumbImg = (id) => (thumbs.get(id) ? `<img alt="" src="${thumbs.get(id)}">` : '');
  // Renders are large: one at a time is read and only a small copy is kept.
  let thumbing = false;
  async function makeThumbs() {
    if (thumbing) return;
    thumbing = true;
    for (let p; (p = pics.find((x) => !thumbs.has(x.id)));) {
      let url = '';
      try {
        const r = await fetch('/pic/' + p.id);
        if (r.ok) {
          const bmp = await createImageBitmap(await r.blob(), { resizeWidth: 320, resizeQuality: 'medium' });
          const cv = new OffscreenCanvas(bmp.width, bmp.height);
          cv.getContext('2d').drawImage(bmp, 0, 0);
          bmp.close();
          url = URL.createObjectURL(await cv.convertToBlob({ type: 'image/webp', quality: 0.8 }));
        }
      } catch { /* half written, or no picture: it stays an empty tile */ }
      thumbs.set(p.id, url);
      const tile = url && document.querySelector(`[data-pic="${p.id}"]`);
      if (tile) tile.innerHTML = thumbImg(p.id);
    }
    thumbing = false;
  }
  window.agentMonPictures = (list) => {
    pics = list;
    const now = new Set(list.map((p) => p.id));
    for (const [id, url] of thumbs) if (!now.has(id)) { if (url) URL.revokeObjectURL(url); thumbs.delete(id); }
    if (route().v === 'queue') render(true);
    makeThumbs();
  };
  const picName = (p) => p.folder + (p.name ? ' / ' + p.name : '');
  const picsCard = () => (pics.length ? card('cx-pics', '', 'Recent pictures', null, '', `<div class="pics">${pics.slice(0, 9).map((p) =>
    `<button data-key="pic-${p.id}" data-pic="${p.id}" title="${esc(picName(p))}" aria-label="${esc(picName(p))}">${thumbImg(p.id)}</button>`).join('')}</div>`) : '');

  // ---------- views ----------
  const views = {
    home(st) {
      const working = st.busy.map((s) => sessionRow(st, s, { short: true }));
      const used = new Set(st.busy.map((s) => sessionKitten(st, s)).filter(Boolean));
      for (const k of st.kitten) if (!used.has(k) && k.mood === 'work') working.push(`<div class="row busy" data-key="k-${esc(k.name + k.text)}">${k.proj ? av(k.proj.name, 'sm') : '<span class="av sm neutral" aria-hidden="true">?</span>'}<div class="row-main"><div class="row-top"><b>${esc(k.text)}</b><span class="when">${esc(ago(k.time))}</span></div><div class="sub">Kitten · ${esc(k.name || 'shared line, any session')}</div>${kbar(k)}</div></div>`);
      const needs = st.needs.map((n) => `<${n.url ? `a href="${esc(n.url)}" target="_blank" rel="noopener"` : 'div'} class="row ${n.tone}${n.pid && app ? ' focusable' : ''}" data-key="n-${esc(n.key)}"${n.pid && app ? ` data-pid="${n.pid}" data-hint="${esc(n.proj ? n.proj.name : '')}" title="Click to bring this window to the front"` : ''}>${n.proj ? av(n.proj.name, 'sm') : ''}<div class="row-main"><div class="row-top"><b>${esc(n.title)}</b>${n.when ? `<span class="when">${esc(ago(n.when))}</span>` : ''}</div><div class="sub">${esc([n.proj && n.proj.name, n.sub].filter(Boolean).join(' · '))}</div></div></${n.url ? 'a' : 'div'}>`);
      const maxAge = Math.max(1, ...st.projects.map((p) => (isFinite(ms(p.lastActive)) ? ms(p.lastActive) : 1)));
      const plist = st.projects.map((p) => {
        const fresh = Math.max(4, 100 - (ms(p.lastActive) / maxAge) * 100);
        const t = p._asks ? tag('bad', 'asking') : p._busy ? tag('busy', 'working') : p._open ? tag('ready', p._open + ' open') : `<span class="when">${esc(ago(p.lastActive))}</span>`;
        return `<a class="prow" href="${projHref(p)}" data-key="p-${esc(p.name)}">${av(p.name, 'sm')}<div class="row-main"><div class="row-top"><b>${esc(p.name)}</b>${t}</div><div class="meter"><span style="width:${fresh.toFixed(0)}%"></span></div></div></a>`;
      });
      return hero(st, tall.matches && scrolledDown ? 'mini held' : '') + `<div class="grid-home"><div class="col">
          ${st.asks.length ? card('asks', 'bad', 'Needs your answer', st.asks.length, '', rowsOr(st.asks.map((s) => sessionRow(st, s)), '')) : ''}
          ${card('working', 'busy', 'Working', working.length, '', rowsOr(working, 'Nothing is running. The hive is resting.'))}
          ${card('ready', 'ready', 'Ready for you', st.ready.length, '<a class="link" href="#sessions">All sessions</a>', '<div class="hint">Finished their turn and waiting on your reply</div>' + rowsOr(st.ready.map((s) => sessionRow(st, s)), 'No session is waiting on you.'))}
        </div><div class="col">
          ${gateCard(st)}
          ${othersCard(st)}
          ${card('open', '', 'The hive', null, '', `<div class="big">${st.running.length}<small>sessions open</small></div><div class="tags">${tag('busy', st.busy.length + ' working')}${st.asks.length ? tag('bad', st.asks.length + ' asking') : ''}${tag('ready', st.ready.length + ' ready')}${tag('plain', st.projects.length + ' projects this month')}</div>`)}
          ${card('look', st.needs.some((n) => n.tone === 'bad') ? 'bad' : st.needs.length ? 'warn' : '', 'Look at', st.needs.length || null, '', rowsOr(needs, 'All clear: no failing CI, no stuck kitten, nothing behind.'))}
          ${card('projects', '', 'Projects', st.projects.length, '<a class="link" href="#projects">Open</a>', '<div class="hint">Bar = how recently it was active</div><div class="plist">' + plist.join('') + '</div>')}
        </div></div>`;
    },
    sessions(st) {
      const order = st.asks.concat(st.busy, st.ready);
      const cards = order.map((s) => card('s-' + s.id, s.st.tone, s.project.name, null, '', sessionRow(st, s)));
      const closed = st.sessions.filter((s) => !s.running && ms(s.lastWrite) < 3 * 86400e3).sort((a, b) => ms(a.lastWrite) - ms(b.lastWrite)).slice(0, 14);
      return `<div class="head"><h1>Sessions</h1><p>Every open Claude Code window, what it is doing, and what you last said to it.${app ? ' Click one to bring its window to the front.' : ''}</p></div>
        <div class="cards">${cards.join('') || card('none', '', 'No open sessions', null, '', '<div class="empty">No Claude Code window is open.</div>')}</div>
        <div style="margin-top:22px">${card('closed', '', 'Closed in the last 3 days', closed.length, '', rowsOr(closed.map((s) => sessionRow(st, s, { short: true })), 'None.'))}</div>`;
    },
    // Your turn board: who waits on you first, then what runs, what just finished, what sits idle.
    board(st) {
      const recent = (s) => ms(s.lastWrite) < 2 * 3600e3;
      const done = st.ready.filter(recent), idle = st.ready.filter((s) => !recent(s));
      const asks = st.asks.map((s) => sessionRow(st, s, { short: true }))
        .concat(st.kitten.filter((k) => k.mood === 'question').map((k) => `<div class="row bad" data-key="bq-${esc(k.name + k.text)}">${k.proj ? av(k.proj.name, 'sm') : ''}<div class="row-main"><div class="row-top"><b>${esc(String(k.text || '').replace(/^Question:\s*/i, ''))}</b><span class="when">${esc(ago(k.time))}</span></div><div class="sub">Asking you · ${esc(k.name || 'kitten')}</div></div></div>`));
      for (const n of jobsAsking(st)) asks.push(`<div class="row bad" data-key="b${esc(n.key)}"><div class="row-main"><div class="row-top"><b>${esc(n.title)}</b><span class="when">${esc(ago(n.when))}</span></div><div class="sub">${esc(n.sub)}</div></div></div>`);
      const col = (key, tone, title, rows, empty) => `<div class="bcol">${card('b-' + key, tone, title, rows.length || null, '', rowsOr(rows, empty))}</div>`;
      return `<div class="head"><h1>Your turn</h1><p>Anything waiting on you comes first.${app ? ' Click a session to bring its window to the front.' : ''}</p></div>
        <div class="kanban">
          ${col('turn', asks.length ? 'bad' : '', 'Your turn', asks, 'Nothing is waiting on you.')}
          ${col('work', st.busy.length ? 'busy' : '', 'Working', st.busy.map((s) => sessionRow(st, s, { short: true })), 'Nothing is running.')}
          ${col('done', done.length ? 'ready' : '', 'Done', done.map((s) => sessionRow(st, s, { short: true })), 'Nothing finished in the last 2 hours.')}
          ${col('idle', '', 'Idle', idle.map((s) => sessionRow(st, s, { short: true })), 'No idle sessions.')}
        </div>`;
    },
    // Day chart: each session's state minute by minute (asking you / working / ready), one day at a time, 30 days kept.
    day(st, arg) {
      wantDay(arg);
      const head = `<div class="head"><h1>Day chart</h1><p>When each agent was working, waiting on you or ready, minute by minute. The last 30 days are kept.</p></div>`;
      if (!hist) return head + card('day-none', '', 'Loading', null, '', '<div class="empty">Reading the history.</div>');
      if (!hist.day) return head + card('day-none', '', 'No history yet', null, '', '<div class="empty">agentMon records a line every minute while it runs. Check back in a few minutes.</div>');
      const i = hist.days.indexOf(hist.day);
      const nav = `<div class="daynav">${i < hist.days.length - 1 ? `<a class="link" href="#day/${hist.days[i + 1]}">&larr; ${esc(hist.days[i + 1])}</a>` : '<span></span>'}<b>${esc(hist.day)}</b>${i > 0 ? `<a class="link" href="#day/${hist.days[i - 1]}">${esc(hist.days[i - 1])} &rarr;</a>` : '<span></span>'}</div>`;
      const start = new Date(hist.day + 'T00:00:00').getTime();
      const rows = new Map();
      for (const l of hist.lines) {
        const m = Math.floor((l.t - start) / 60000);
        if (m < 0 || m >= 1440) continue;
        for (const [id, name, leaf, s] of l.s) {
          if (!rows.has(id)) rows.set(id, { label: name || leaf, leaf, mins: new Map() });
          const r = rows.get(id);
          if (name) r.label = name;
          r.mins.set(m, s);
        }
      }
      const tone = { a: 'var(--bad)', b: 'var(--busy)', r: 'var(--ready)' };
      const bars = [...rows.entries()].map(([id, r]) => {
        const runs = [];
        let cur = null;
        for (const m of [...r.mins.keys()].sort((a, b) => a - b)) {
          const s = r.mins.get(m);
          if (cur && cur.s === s && m - cur.end <= 2) cur.end = m + 1;
          else { cur = { s, from: m, end: m + 1 }; runs.push(cur); }
        }
        const busy = runs.filter((x) => x.s === 'b').reduce((a, x) => a + x.end - x.from, 0);
        const rects = runs.map((x) => `<rect x="${x.from}" y="0" width="${x.end - x.from}" height="10" fill="${tone[x.s]}" opacity="${x.s === 'r' ? 0.35 : 1}"/>`).join('');
        return `<div class="drow" data-key="d-${esc(id)}"><div class="dlabel"><b>${esc(r.label)}</b><small>${esc(r.leaf)} · ${fmt(busy * 60)} working</small></div><svg class="dbar" viewBox="0 0 1440 10" preserveAspectRatio="none">${rects}</svg></div>`;
      });
      const axis = `<div class="drow daxis"><div class="dlabel"></div><div class="dticks">${[0, 3, 6, 9, 12, 15, 18, 21].map((h) => `<span style="left:${(h / 24) * 100}%">${h}:00</span>`).join('')}</div></div>`;
      const key = `<div class="tags">${tag('bad', 'asking you')}${tag('busy', 'working')}${tag('ready', 'ready')}</div>`;
      return head + card('day', '', 'Sessions', rows.size || null, nav, key + (bars.length ? `<div class="dchart">${axis}${bars.join('')}</div>` : '<div class="empty">No sessions were open that day.</div>'));
    },
    // Mail: the agents' mailbox (agentmon-mcp), for review. The full log, bodies included; on this PC only.
    mail() {
      const head = `<div class="head"><h1>Agent mail</h1><p>Messages between agents on this PC (Claude Code sessions and Codex), kept for your review. Message bodies stay on this PC.</p></div>`;
      if (!app) return head + card('mail-none', '', 'Not on the web', null, '', '<div class="empty">The mail log stays on the PC.</div>');
      wantMail();
      if (!mailbox) return head + card('mail-none', '', 'Loading', null, '', '<div class="empty">Reading the mailbox.</div>');
      const iso = (t) => new Date(t).toISOString();
      const names = new Map(mailbox.peers.map((p) => [p.handle, p.name]));
      const who = (h, n) => esc(n || names.get(h) || h || 'An agent');
      // Older log lines can lack the sender's name: say where it worked instead.
      const named = (h, n, e) => (h === 'someone' && !n ? `An agent in ${esc(e.project || 'an unknown folder')}` : who(h, n));
      const sender = (e) => named(e.from, e.fromName, e);
      const peers = mailbox.peers.slice().sort((a, b) => (b.online - a.online) || (b.last - a.last)).map((p) => {
        const pairs = (p.pairs || []).map((h) => names.get(h) || h);
        return `<div class="row ${p.online ? 'ready' : ''}" data-key="mp-${esc(p.handle)}"><div class="row-main"><div class="row-top"><b>${esc(p.name)}</b>${tag(p.online ? 'ready' : 'plain', p.online ? 'online' : 'offline')}<span class="when">${esc(ago(iso(p.last)))}</span></div><div class="sub">${esc(p.client)} · ${p.project ? esc(p.project) : 'no workspace yet'} · <span class="mono-line">${esc(p.handle)}</span></div>${pairs.length ? `<div class="sub">paired with ${esc(pairs.join(', '))}</div>` : ''}</div></div>`;
      });
      const pending = new Set(mailbox.pending.map((m) => m.id));
      // A Codex that never named its folder says nothing useful.
      const byId = new Map(mailbox.log.filter((e) => e.event === 'send' || e.event === 'research').map((e) => [e.id, e]));
      const mailRef = (e) => { const m = byId.get(e.id); return m ? `the ${esc(m.kind.replace('_', ' '))} from ${sender(m)}` : 'an earlier message'; };
      const log = mailbox.log.filter((e) => e.event !== 'register' || e.project).map((e, i) => {
        const when = `<span class="when">${esc(ago(iso(e.at)))}</span>`;
        if (e.event === 'send' || e.event === 'research') return `<div class="row ${pending.has(e.id) ? 'busy' : ''}" data-key="ml-${i}"><div class="row-main"><div class="row-top"><b>${sender(e)} &rarr; ${named(e.to, e.toName, e)}</b>${tag(e.kind === 'blocked' || e.kind === 'declined' || e.kind === 'failed' ? 'bad' : e.kind === 'done' || e.kind === 'accepted' || e.kind === 'report' ? 'ready' : 'plain', e.kind.replace('_', ' '))}${pending.has(e.id) ? tag('busy', 'unread') : ''}${when}</div><div class="sub">${e.project ? 'in ' + esc(e.project) : 'no project given'}${e.replyTo ? ' · answers ' + mailRef({ id: e.replyTo }) : ''}</div>${e.title ? `<div class="sub"><b>Why:</b> ${esc(e.title)}</div>` : ''}<div class="said msg"><div class="msg-t">${esc(e.body)}</div></div></div></div>`;
        const what = e.event === 'register' ? `${who(e.handle, e.name)} opened in ${esc(e.project)} and joined the mailbox` : e.event === 'ack' ? `${who(e.by)} read ${mailRef(e)}` : e.event === 'expired' ? `A message from ${who(e.from)} to ${who(e.to)} expired${e.acked ? '' : ' unread'}` : e.event === 'clear' ? 'Mailbox cleared' : esc(e.event);
        return `<div class="sub mail-ev" data-key="ml-${i}">${what} · ${esc(ago(iso(e.at)))}</div>`;
      });
      return head + `<div class="grid-home"><div class="col">
          ${card('mail-log', mailbox.pending.length ? 'busy' : '', 'Log', mailbox.log.length || null, '<button class="link" id="mail-clear" title="Delete waiting messages and the peer list; the log stays">Clear mailbox</button>', log.length ? `<div class="rows">${log.join('')}</div>` : '<div class="empty">No mail yet.</div>')}
        </div><div class="col">
          ${card('mail-peers', '', 'Agents', mailbox.peers.length || null, '', rowsOr(peers, 'No agent has joined the mailbox in the last day.'))}
        </div></div>`;
    },
    read(st, arg) {
      const s = st.sessions.find((x) => x.id === arg);
      const head = `<div class="head"><h1>${esc(s ? sessName(s) : 'Session')}</h1><p>${s ? esc(s.project.name) + ' · ' : ''}The latest turns of this session, read-only. Tool output and thinking are left out.</p></div>`;
      if (!app) return head + card('read-none', '', 'Not on the web', null, '', '<div class="empty">Conversations stay on the PC.</div>');
      wantTranscript(arg);
      if (!tr || tr.id !== arg) return head + card('read-none', '', 'Loading', null, '', '<div class="empty">Reading the transcript.</div>');
      if (tr.error) return head + card('read-none', 'warn', 'Not found', null, '', `<div class="empty">${esc(tr.error)}</div>`);
      const items = tr.items.map((x, i) => x.who === 'tool'
        ? `<div class="said tool" data-key="r-${i}"><span class="who">tool</span>${esc(x.text)}</div>`
        : `<div class="said ${x.who === 'you' ? 'you' : ''} msg" data-key="r-${i}"><span class="who">${x.who}</span><div class="msg-t">${esc(x.text)}</div></div>`);
      return head + card('read', '', 'Conversation', tr.items.length, '<a class="link" href="#sessions">All sessions</a>', (tr.cut ? '<div class="hint">Only the latest turns are shown.</div>' : '') + `<div class="transcript">${items.join('') || '<div class="empty">No turns yet.</div>'}</div>`);
    },
    projects(st, arg) {
      const sel = st.projects.find((p) => p.name === arg) || st.projects[0];
      const picks = st.projects.map((p) => {
        const state = p._asks ? 'asking you' : p._busy ? 'working' : p._open ? p._open + ' open' : 'active ' + ago(p.lastActive);
        const tone = p._asks ? 'bad' : p._busy ? 'busy' : p._open ? 'ready' : '';
        const tags = [p.git ? tag('plain', p.git.branch) : '', p._dirty ? tag('warn', p._dirty + ' uncommitted') : '', p.prs.length ? tag('', p.prs.length + ' PR' + (p.prs.length > 1 ? 's' : '')) : '',
          p.runs.some((r) => r.result === 'fail') ? tag('bad', 'CI failing') : ''].join('');
        return `<button class="card pick" data-key="pk-${esc(p.name)}" data-tone="${tone}" data-name="${esc(p.name)}" aria-pressed="${p === sel}">${av(p.name)}<div class="row-main"><div class="state">${esc(state)}</div><h3>${esc(p.name)}</h3><div class="tags">${tags}</div></div></button>`;
      });
      return `<div class="head"><h1>Projects</h1><p>Pick a project to see its sessions, git, PRs and where you left off.</p></div>
        <div class="split"><div class="picks">${picks.join('')}</div><aside class="card detail" id="detail" data-key="detail-${esc(sel ? sel.name : '')}">${sel ? detail(st, sel) : ''}</aside></div>`;
    },
    prs(st) {
      const cards = st.projects.filter((p) => p.prs.length || p.runs.length).map((p) =>
        card('pr-' + p.name, p.runs.some((r) => r.result === 'fail') || p.prs.some((x) => x.checks === 'fail') ? 'bad' : '', p.name, p.prs.length || null, '', `<div class="rows">${prRows(p)}</div>`));
      return `<div class="head"><h1>Pull requests and CI</h1><p>Open PRs on your repos, your PRs upstream, and each repo's latest CI run. Checked every 10 minutes.</p></div>
        <div class="cards">${cards.join('') || card('none', '', 'Nothing open', null, '', '<div class="empty">No open PRs or CI runs found.</div>')}</div>`;
    },
    queue(st) {
      const p = gateParts(st);
      const cx = codexQueue(st);
      const pick = (id, name, on, wait) => `<button class="lane-tab ${id}" data-lane="${id}" aria-pressed="${lane === id}"><b>${name}</b><span>${on} working · ${wait} waiting</span></button>`;
      const head = `<div class="head"><h1>Orchestration queue</h1></div>${questionCard(st)}${cx ? `<div class="lane-tabs" data-key="lane-tabs">${pick('claude', 'This PC', p ? p.g.jobs.length : 0, p ? p.g.waiting.length : 0)}${pick('codex', 'Research', (st.codex.jobs || []).length, (st.codex.waiting || []).length)}</div>` : ''}`;
      const lanes = (claude) => `<div class="lanes${cx ? ' two show-' + lane : ''}"><section class="lane claude" data-key="lane-claude"><div class="lane-h"><h2>This PC's queue</h2><p>Builds, tests and renders from every agent, taking turns.</p></div>${claude}</section>${cx}</div>`;
      if (!p) return head + lanes(card('none', '', 'The gate is starting', null, '', '<div class="empty">No queue data yet.</div>'));
      const howto = `<div class="rows mono-help">
        <div class="sub"><b>agentmon-run guide</b> · the rules, for any agent · <b>agentmon-run checkin</b> · say hello, get the news</div>
        <div class="sub"><b>agentmon-run -- &lt;command&gt;</b> · wait for a turn, then run it</div>
        <div class="sub"><b>agentmon-run hold --for 45m</b> · keep one slot for a series, then <b>agentmon-run release</b></div>
        <div class="sub"><b>agentmon-run batch -- "a" "b"</b> · several commands in one turn</div>
        <div class="sub"><b>--exclusive</b> stops everything · <b>--game-test</b> leaves room for one compile or unit test job</div>
        <div class="sub">Jobs that could collide take turns on their own</div></div>`;
      const ago = (m) => (m < 5 ? 'just now' : m < 60 ? `${m} min ago` : `${Math.floor(m / 60)} h ago`);
      const seen = p.g.checkins || [];
      // Agents check in while they have work for the gate; 30 minutes without a check-in counts as idle.
      const active = seen.filter((c) => c.mins < 30).length;
      const agents = seen.length ? `<div class="rows">${seen.map((c) => c.mins < 30
        ? `<div class="sub"><b>${esc(c.session)}</b> · active · checked in ${ago(c.mins)}</div>`
        : `<div class="sub" style="opacity:.55"><b>${esc(c.session)}</b> · idle · last check-in ${ago(c.mins)}</div>`).join('')}</div>`
        : '<div class="empty">No agent has checked in today.</div>';
      return head + lanes(`${card('q-now', p.g.jobs.length ? 'busy' : '', 'Working now', p.g.jobs.length || null, '', p.gauges + p.now)}
          ${card('q-next', p.g.waiting.length ? 'warn' : '', 'Up next', p.g.waiting.length || null, '', '<div class="hint">In turn order. Start times come from how long the same command took before.</div>' + p.next)}
          ${card('q-agents', active ? 'busy' : '', 'Agents', active || null, '', agents)}`) + `<div class="foot">${card('q-how', '', 'How agents join', null, '', howto)}</div>`;
    },
  };

  // Which queue a narrow window shows; a wide one shows both side by side.
  let lane = 'claude';
  // The jobs agents gave Codex. Nothing when the data comes from an older widget.
  // What Mote does beside the research queue: the newest job's work (each for 20 s at least), a hop when a job ends well,
  // and with nothing to do it sits, then sleeps after 10 minutes.
  const moteNow = { clip: '', since: 0 };
  function moteClip(jobs, recent) {
    if (matchMedia('(prefers-reduced-motion: reduce)').matches) return 'mote';
    const now = Date.now(), last = recent[0];
    if (last && last.ok && now - last.at < 2500) { moteNow.clip = ''; return 'mote-eureka'; }
    if (!jobs.length) { moteNow.clip = ''; return last && now - last.at < 600000 ? 'mote-sit' : 'mote-sleep'; }
    const doing = jobs.reduce((a, b) => (b.started > a.started ? b : a)).doing || '';
    const clip = doing.startsWith('reading') ? 'mote-read' : doing.startsWith('searching') ? 'mote-search' : 'mote-write';
    if (clip !== moteNow.clip && now - moteNow.since > 20000 || !moteNow.clip) { moteNow.clip = clip; moteNow.since = now; }
    return moteNow.clip;
  }
  function codexQueue(st) {
    const c = st.codex;
    if (!c) return '';
    const jobs = c.jobs || [], waiting = c.waiting || [], recent = c.recent || [], todo = c.todo || [];
    if (app) wantPics();
    const mote = app ? `<img class="mote" src="/art/${moteClip(jobs, recent)}.webp" alt="">` : ''; // the web copy has no pictures
    const since = (t) => fmt((Date.now() - t) / 1000);
    const row = (key, tone, x, when, tags) => `<div class="row ${tone}" data-key="${esc(key)}">${av(x.project || '?', 'sm')}<div class="row-main">
        <div class="row-top"><b>${esc(x.session || x.project || 'An agent')}</b><span class="when">${esc(when)}</span></div>
        ${x.title ? `<div class="sub">${esc(x.title)}</div>` : ''}${x.said || x.doing ? `<div class="doing"><b>Now:</b> ${esc(x.said || x.doing)}</div>` : ''}<div class="tags">${x.project ? tag('plain', x.project) : ''}${tags || ''}</div></div></div>`;
    const work = (j) => tag('plain', j.kind === 'build' ? 'building' : 'research') + (j.steps ? tag('plain', j.steps === 1 ? '1 step' : j.steps + ' steps') : '') + (j.subs ? tag('busy', j.subs === 1 ? '1 helper' : j.subs + ' helpers') : '');
    const gauge = (label, pct, text, warn) => `<div class="gauge ${warn ? 'warn' : ''}"><span class="label">${label}</span><div class="meter"><span style="width:${Math.min(100, Math.max(2, pct)).toFixed(0)}%"></span></div><span class="gv">${esc(text)}</span></div>`;
    const resets = c.resets ? `<div class="sub">The week starts over ${esc(new Date(c.resets).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' }))}</div>` : '';
    const gauges = `<div class="gauges">${gauge('Places', 100 * jobs.length / Math.max(1, c.places), `${jobs.length} of ${c.places} in use`, jobs.length >= c.places)}
        ${c.used != null ? gauge('Week', c.used, Math.round(c.used) + '% used', c.used >= 90) + resets : ''}</div>`;
    return `<section class="lane codex" data-key="lane-codex"><div class="lane-h">${mote}<h2>Research queue</h2><p>Research and Blender jobs from every agent, done by Codex.</p></div>
        ${card('cx-now', jobs.length ? 'busy' : '', 'Working now', jobs.length || null, '', gauges + rowsOr(jobs.map((j) => row('cj-' + j.pid, 'busy', j, since(j.started), work(j))), 'No research right now.'))}
        ${app ? picsCard() : ''}
        ${card('cx-next', waiting.length ? 'warn' : '', 'Up next', waiting.length || null, '', rowsOr(waiting.map((w) => row('cw-' + w.pid, 'warn', w, 'waiting ' + since(w.created))), 'Nothing waiting.'))}
        ${c.todo ? card('cx-todo', todo.length < 3 ? 'warn' : '', 'To-do list', todo.length || null, '', `<div class="hint">${todo.length < 3 ? (todo.length ? 'Nearly empty.' : 'Empty.') + ' Agents can add jobs for later.' : 'agentMon starts the next one when a place is free.'}</div>`
          + (todo.length ? `<div class="rows">${todo.map((w) => row('ct-' + w.id, '', w, 'added ' + ago(w.created), tag('plain', w.kind === 'build' ? 'Blender' : 'research'))).join('')}</div>` : '')) : ''}
        ${card('cx-recent', '', 'Recently finished', null, '', rowsOr(recent.map((r) => row('cr-' + r.at + r.session, r.ok ? '' : 'bad', r, ago(r.at),
          tag(r.ok ? 'good' : 'bad', r.ok ? 'done' : 'failed') + tag('plain', 'took ' + fmt(r.seconds)))), 'No finished jobs yet.'))}
      </section>`;
  }

  // Every other agent on the machine (Claude runs without a window, other agent tools) and background jobs.
  function othersCard(st) {
    if (!st.agents.length && !st.jobs.length) return '';
    const now = Date.now();
    // One row per kind: an editor extension (Codex in VS Code) starts a copy in every editor window.
    const kinds = new Map();
    for (const a of st.agents) (kinds.get(a.kind) || kinds.set(a.kind, []).get(a.kind)).push(a);
    const agentRows = [...kinds].map(([kind, list]) => {
      const busy = list.filter((a) => a.cpuAt && now - a.cpuAt < 120000);
      const a = busy[0] || list[0];
      const oldest = Math.min(...list.map((x) => x.started || now));
      const sub = list.length > 1 ? `${list.length} processes${busy.length ? ` · ${busy.length} working` : ''}` : `process ${a.pid}`;
      return `<div class="row ${busy.length ? 'busy' : 'ready'}${app ? ' focusable' : ''}" data-key="ag-${esc(kind)}"${app ? ` data-pid="${a.pid}" data-hint="" title="Click to bring its window to the front"` : ''}>
        <span class="av sm neutral" aria-hidden="true">${esc(kind.slice(0, 2))}</span><div class="row-main">
        <div class="row-top"><b>${esc(kind)}</b>${tag(busy.length ? 'busy' : 'ready', busy.length ? 'working' : 'quiet')}<span class="when">${esc(fmt((now - oldest) / 1000))}</span></div>
        <div class="sub">${sub}</div></div></div>`;
    });
    const jobRows = st.jobs.map((j) => `<div class="row ${j.needs ? 'warn' : 'busy'}" data-key="jb-${esc(j.id)}"><div class="row-main">
        <div class="row-top"><b>${esc(j.detail || 'Background job')}</b>${tag(j.needs ? 'warn' : 'plain', j.state || 'running')}<span class="when">${esc(ago(j.updated))}</span></div>
        ${j.needs ? `<div class="said kit"><span class="who">needs you</span>${esc(j.needs)}</div>` : ''}</div></div>`);
    return card('others', jobRows.some((r) => r.includes('needs you')) ? 'warn' : '', 'Other agents and jobs', kinds.size + st.jobs.length, '',
      `<div class="rows">${agentRows.join('')}${jobRows.join('')}</div>`);
  }

  // The usual length of a gated command (one earlier run is enough to go on), in seconds.
  function gateTypical(x) {
    const l = times.gate[gateKey(x)];
    if (!l || !l.length) return null;
    const a = l.slice().sort((p, q) => p - q);
    return a[Math.floor(a.length / 2)];
  }
  // When each waiting entry should start: the running work's time left (a hold: until it runs out), then
  // the usual length of everything ahead of it, spread over the free slots. null when part of it is unknown.
  function queueEtas(g) {
    const now = Date.now();
    const free = [];
    // Behind a running exclusive job or game test nothing starts before it ends, except jobs that may run beside the test.
    let testLeft = 0;
    for (const j of g.jobs) {
      if (j.paused || !j.gated) continue;
      const t = gateTypical(j);
      const left = j.kind === 'hold' ? (j.expires ? Math.max(0, (j.expires - now) / 1000) : null) : t == null ? null : Math.max(30, t - (now - j.started) / 1000);
      free.push(left);
      if (j.exclusive || j.gameTest) testLeft = left || 0;
    }
    while (free.length < Math.max(1, g.slots - (g.shortSlots || 0))) free.push(0);
    for (let i = 0; i < free.length; i++) if (free[i] != null) free[i] = Math.max(free[i], testLeft);
    const besideTest = g.jobs.some((j) => j.gameTest);
    return g.waiting.map((w) => {
      if (besideTest && w.besideGame) return null;
      if (free.some((f) => f == null)) return null;
      free.sort((a, b) => a - b);
      const at = free[0];
      const t = w.kind === 'hold' ? null : gateTypical(w);
      free[0] = t == null ? null : at + t;
      return at;
    });
  }
  // Cancel / stop / release a queue entry from the widget (the agent's agentmon-run exits 4). The first click arms
  // the button ("Sure?"), a second click within 4 s does it.
  const armed = new Map();
  function qAct(act, label) {
    if (!app || /:(undefined)?$/.test(act)) return '';
    const on = (armed.get(act) || 0) > Date.now();
    return `<button class="qx${on ? ' armed' : ''}" data-act="${esc(act)}" title="${esc(label)} it (click twice)">${on ? 'Sure? ' + esc(label) : esc(label)}</button>`;
  }
  // Moves waiting entry i to stand ahead of the entry now at `to` (past the last = the end of the line).
  function qMoves(list, i, name) {
    if (!app) return '';
    const btn = (to, text, what) => `<button class="qx mv" data-act="${esc('move:' + list[i].id + ':' + (list[to] ? list[to].id : ''))}" title="${what}" aria-label="${what}: ${esc(name)}">${text}</button>`;
    return (i ? btn(0, 'Next', 'Move to the front of the line') : '') + (i > 1 ? btn(i - 1, '↑', 'Move up') : '') + (i < list.length - 1 ? btn(i + 2, '↓', 'Move down') : '');
  }
  function queueAction(b) {
    const act = b.dataset.act;
    if (act.startsWith('move:')) { post(act); return; }
    if ((armed.get(act) || 0) > Date.now()) {
      armed.delete(act);
      b.disabled = true;
      post(act);
    } else {
      armed.set(act, Date.now() + 4000);
      setTimeout(() => render(false), 4050);
      render(false);
    }
  }
  window.agentMonNote = (text) => toast(text);
  // The build gate: machine gauges, what holds a slot, what waits for one (with when it should start).
  function gateParts(st) {
    const g = st.gate;
    if (!g) return null;
    const byId = new Map(st.sessions.map((s) => [s.id, s]));
    const who = (x) => { const s = x.sid && byId.get(x.sid); return s ? sessName(s) : x.session || x.exe || 'unknown'; };
    const proj = (x) => { const s = x.sid && byId.get(x.sid); return s ? s.project.name : ''; };
    const used = g.jobs.filter((j) => !j.paused).length;
    const cpuTone = g.cpu >= g.maxCpu ? 'warn' : '';
    const memTone = g.freeGb < g.minFreeGb ? 'warn' : '';
    const gauge = (label, frac, text, tone) => `<div class="gauge ${tone}"><span class="label">${label}</span><div class="meter"><span style="width:${Math.min(100, Math.max(2, frac * 100)).toFixed(0)}%"></span></div><span class="gv">${esc(text)}</span></div>`;
    // The status line the agent keeps under the same name says in plain words what it is doing.
    const doing = (x) => { const k = x.session && st.kitten.find((l) => l.name === x.session); return k && k.text && !/^waiting:.*\b(queue|turn|slot)\b/i.test(k.text) ? `<div class="doing"><b>Now:</b> ${esc(k.text)}</div>` : ''; };
    // A Blender run for Codex is a long command line; the lock says which model it is for.
    const cmdLine = (x) => {
      const locks = x.locks || [];
      if (!locks.includes('codex-blender')) return x.cmd;
      const folder = locks.find((l) => l !== 'codex-blender' && !l.startsWith('out:'));
      return 'Codex: Blender run' + (folder ? ' for ' + folder.split(/[\\/]/).pop().replace(/_/g, ' ').trim() : '');
    };
    const jobRow = (j) => {
      const secs = j.started ? (Date.now() - j.started) / 1000 : null;
      const hold = j.kind === 'hold';
      const act = j.gated ? qAct('cancel:' + j.id, hold ? 'Release' : 'Stop') : j.game ? '' : qAct('stop:' + j.pid, 'Stop');
      const what = hold ? `slot reserved for a series of commands${j.expires ? ' · ' + fmt((j.expires - Date.now()) / 1000) + ' left' : ''}` : j.gated ? cmdLine(j) : j.exe;
      const tags = [hold ? tag('busy', 'reserved') : j.kind === 'batch' ? tag('good', 'batch') : j.gated ? tag('good', 'through the gate') : j.game ? tag('plain', 'game') : tag('warn', 'outside the gate'),
        j.exclusive ? tag('bad', 'exclusive') : j.gameTest ? tag('warn', 'game test') : '', (j.locks || []).length ? tag('plain', 'lock: ' + j.locks.map((l) => l.split(/[\\/]/).pop()).join(', ')) : '',
        j.paused ? tag('bad', 'paused by agentMon · ' + fmt((Date.now() - j.paused) / 1000)) : '',
        j.stalled ? tag('bad', 'stalled · almost no CPU for ' + fmt((Date.now() - j.stalled) / 1000 + 600)) : ''].join('');
      const pid = app && j.sid && byId.get(j.sid) ? byId.get(j.sid).pid : 0;
      return `<div class="row ${j.paused || j.stalled ? 'warn' : 'busy'}${pid ? ' focusable' : ''}" data-key="j-${j.pid}"${pid ? ` data-pid="${pid}" data-hint="${esc(proj(j))}"` : ''}>${proj(j) ? av(proj(j), 'sm') : '<span class="av sm neutral" aria-hidden="true">⚙</span>'}<div class="row-main">
        <div class="row-top"><b>${esc(who(j))}</b><span class="when">${secs != null ? esc(fmt(secs)) : ''}</span>${act}</div>
        ${doing(j)}<div class="sub mono-line">${esc(what)}</div><div class="tags">${tags}</div></div></div>`;
    };
    const etas = queueEtas(g);
    const waitRow = (w, i) => {
      const pid = app && w.sid && byId.get(w.sid) ? byId.get(w.sid).pid : 0;
      const eta = etas[i];
      const when = eta == null ? (i ? `after ${i} ahead` : 'next') : eta < 45 ? 'starts any moment' : `starts in about ${fmt(eta)}`;
      const what = w.kind === 'hold' ? 'a slot for a series of commands' : cmdLine(w);
      const tags = [w.kind === 'hold' ? tag('busy', 'hold') : w.kind === 'batch' ? tag('good', 'batch') : '', w.exclusive ? tag('bad', 'exclusive') : w.gameTest ? tag('warn', 'game test') : '',
        (w.locks || []).length ? tag('plain', 'lock: ' + w.locks.map((l) => l.split(/[\\/]/).pop()).join(', ')) : '',
        w.afterGame ? tag('ready', g.gaming ? 'after the game · keeps its place' : 'after a game') : '', tag('plain', when)].join('');
      return `<div class="row warn${pid ? ' focusable' : ''}" data-key="w-${w.pid}"${pid ? ` data-pid="${pid}" data-hint="${esc(proj(w))}"` : ''}><span class="qpos">${i + 1}</span><div class="row-main">
        <div class="row-top"><b>${esc(who(w))}</b><span class="when">waiting ${esc(fmt((Date.now() - w.created) / 1000))}</span>${qMoves(g.waiting, i, who(w))}${qAct('cancel:' + w.id, 'Cancel')}</div>
        <div class="sub mono-line">${esc(what)}</div><div class="tags">${tags}</div></div></div>`;
    };
    const gauges = `<div class="gauges">
        ${gauge('CPU', g.cpu / 100, Math.round(g.cpu) + '%', cpuTone)}
        ${gauge('Memory', 1 - g.freeGb / Math.max(1, g.totalGb), g.freeGb.toFixed(1) + ' GB free', memTone)}
        ${g.gpu != null ? gauge('GPU', g.gpu / 100, Math.round(g.gpu) + '%', g.gpu >= 90 ? 'warn' : '') : ''}
        ${g.vramTotalGb ? gauge('VRAM', g.vramGb / g.vramTotalGb, g.vramGb.toFixed(1) + ' of ' + g.vramTotalGb + ' GB', g.vramGb / g.vramTotalGb >= 0.9 ? 'warn' : '') : ''}
        ${gauge('Slots', used / Math.max(1, g.slots), used + ' of ' + g.slots + ' in use', used >= g.slots ? 'warn' : '')}</div>${g.gaming
          ? `<div class="hint gaming">${tag('ready', 'game mode')} ${esc(g.gaming)} is running: jobs run at low priority</div>` : ''}`;
    const now = g.jobs.length ? `<div class="rows">${g.jobs.map(jobRow).join('')}</div>` : '<div class="empty">No heavy work running.</div>';
    const next = g.waiting.length ? `<div class="rows">${g.waiting.map(waitRow).join('')}</div>` : '<div class="empty">Nothing waiting.</div>';
    const tone = g.jobs.some((j) => j.paused) || g.waiting.length ? 'warn' : g.jobs.length ? 'busy' : '';
    return { g, gauges, now, next, tone };
  }
  function gateCard(st) {
    const p = gateParts(st);
    if (!p) return '';
    const body = p.gauges + p.now + (p.g.waiting.length ? `<div class="label" style="margin:12px 0 6px">Up next</div>${p.next}` : '');
    return card('gate', p.tone, 'Orchestration queue', p.g.jobs.length + p.g.waiting.length || null, '<a class="link" href="#queue">Open</a>', body);
  }

  function prRows(p) {
    const prs = p.prs.map((x) => {
      const ck = x.checks === 'fail' ? tag('bad', 'checks failing') : x.checks === 'running' ? tag('warn', 'checks running') : x.checks === 'pass' ? tag('good', 'checks pass') : '';
      return `<a class="row ${x.checks === 'fail' ? 'bad' : ''}" data-key="x-${esc(x.url)}" href="${esc(x.url)}" target="_blank" rel="noopener"><div class="row-main"><div class="row-top"><b>#${x.number} ${esc(x.title)}</b></div><div class="tags">${x.draft ? tag('plain', 'draft') : ''}${ck}${tag('plain', x.branch)}<span class="small muted">${esc(x.repo)}</span></div></div></a>`;
    });
    const runs = p.runs.map((r) => `<a class="row ${r.result === 'fail' ? 'bad' : ''}" data-key="r-${esc(r.url)}" href="${esc(r.url)}" target="_blank" rel="noopener"><div class="row-main"><div class="row-top"><b>${esc(r.workflow)}</b>${tag(r.result === 'pass' ? 'good' : r.result === 'fail' ? 'bad' : 'warn', String(r.state || r.result || '').replace('_', ' '))}<span class="when">${esc(ago(r.created))}</span></div><div class="sub">Latest CI run · ${esc(r.repo)} on ${esc(r.branch)}</div></div></a>`);
    return prs.join('') + runs.join('');
  }

  function detail(st, p) {
    const g = p.git;
    const sess = st.sessions.filter((s) => s.project === p).sort((a, b) => (b.running - a.running) || ms(a.lastWrite) - ms(b.lastWrite));
    const kl = kittenFor(st, p);
    const failing = p.runs.filter((r) => r.result === 'fail').length + p.prs.filter((x) => x.checks === 'fail').length;
    let h = `<div class="dhead">${av(p.name, 'lg')}<div class="row-main"><div class="label">Last active ${esc(ago(p.lastActive))}</div><h2>${esc(p.name)}</h2><div class="path">${esc(p.root)}</div></div></div>
      <div class="stats">
        <div class="stat ${p._busy ? 'busy' : ''}"><b>${p._open}</b><span>open sessions</span></div>
        <div class="stat ${p._dirty ? 'warn' : ''}"><b>${p._dirty}</b><span>uncommitted files</span></div>
        <div class="stat"><b>${p.prs.length}</b><span>open PRs</span></div>
        <div class="stat ${failing ? 'bad' : ''}"><b>${failing}</b><span>failing checks</span></div></div>`;
    if (kl.length) h += `<div class="sec"><span class="label">Kitten</span><div class="rows">${kl.map((k) => `<div class="row ${k.mood === 'problem' ? 'bad' : k.mood === 'waiting' ? 'warn' : 'busy'}"><div class="row-main"><div class="row-top"><b>${esc(k.text)}</b><span class="when">${esc(ago(k.time))}</span></div><div class="sub">${esc(k.name)}</div>${kbar(k)}</div></div>`).join('')}</div></div>`;
    if (p.leftOff.lines.length || p.leftOff.todoCount) h += `<div class="sec"><span class="label">Where you left off</span>${p.leftOff.lines.map((l) => `<div class="note">${esc(l)}</div>`).join('')}${p.leftOff.todoCount ? `<div class="small muted" style="margin-top:6px">${p.leftOff.todoCount} todo files in .claude\\todo</div>` : ''}</div>`;
    h += `<div class="sec"><span class="label">Claude sessions</span>${rowsOr(sess.map((s) => sessionRow(st, s)), 'None.')}</div>`;
    if (g) {
      const ab = [g.ahead ? g.ahead + ' ahead' : '', g.behind ? g.behind + ' behind' : ''].filter(Boolean).join(', ');
      h += `<div class="sec"><span class="label">Git</span><div class="tags">${tag('plain', g.branch)}${g.changed ? tag('warn', g.changed + ' changed') : tag('good', 'clean')}${ab ? `<span class="small muted">${esc(ab)} ${esc(g.upstream)}</span>` : ''}</div>`;
      if (g.worktrees.length) {
        const dirty = g.worktrees.filter((w) => w.changed);
        h += `<div class="small muted" style="margin-top:8px">${g.worktrees.length} worktrees, ${dirty.length} with uncommitted work</div>` +
          dirty.map((w) => `<div class="wt"><code>${esc(w.leaf)}</code><span class="muted">${esc(w.branch)}</span><span class="n">${w.changed} changed</span></div>`).join('');
      }
      h += '</div>';
    }
    if (p.prs.length || p.runs.length) h += `<div class="sec"><span class="label">PRs and CI</span><div class="rows">${prRows(p)}</div></div>`;
    return h;
  }

  // ---------- in-place patching ----------
  // Updates the live DOM to match new markup: same-key / same-position nodes are patched, so running
  // animations (bees, building cells) keep going and nothing flashes. New keyed HTML rows slide in.
  function morph(a, b) {
    if (a.nodeType !== b.nodeType || a.nodeName !== b.nodeName) { a.replaceWith(b); return; }
    if (a.nodeType === 3 || a.nodeType === 8) { if (a.nodeValue !== b.nodeValue) a.nodeValue = b.nodeValue; return; }
    if (a.nodeType !== 1) return;
    if (a.id === 'flyers' || a.nodeName === 'CANVAS') return;
    for (const at of Array.from(a.attributes)) if (!b.hasAttribute(at.name)) a.removeAttribute(at.name);
    for (const at of Array.from(b.attributes)) if (a.getAttribute(at.name) !== at.value) a.setAttribute(at.name, at.value);
    morphChildren(a, b);
  }
  function morphChildren(a, b) {
    const keyed = new Map();
    for (const c of Array.from(a.childNodes)) if (c.nodeType === 1 && c.dataset && c.dataset.key) keyed.set(c.dataset.key, c);
    const next = Array.from(b.childNodes);
    let i = 0;
    for (const nb of next) {
      const k = nb.nodeType === 1 && nb.dataset ? nb.dataset.key : null;
      let old = k ? keyed.get(k) : a.childNodes[i];
      if (k && old) keyed.delete(k);
      if (old && !k && old.nodeType === 1 && old.dataset && old.dataset.key) old = null;
      if (old) {
        if (a.childNodes[i] !== old) a.insertBefore(old, a.childNodes[i] || null);
        morph(old, nb);
      } else {
        if (k && nb.nodeType === 1 && !(nb instanceof SVGElement)) nb.classList.add('enter');
        if (k && nb instanceof SVGElement && nb.classList.contains('cell')) nb.classList.add('born');
        a.insertBefore(nb, a.childNodes[i] || null);
      }
      i++;
    }
    while (a.childNodes.length > i) a.removeChild(a.lastChild);
  }
  function parse(html) { const t = document.createElement('template'); t.innerHTML = html; return t.content; }

  // ---------- render ----------
  function route() {
    const [v, ...rest] = (location.hash.slice(1) || 'home').split('/');
    return { v: views[v] ? v : 'home', arg: decodeURIComponent(rest.join('/')) };
  }
  let renderTimer = 0, shownHtml = '';
  function render(viaNav) {
    const t0 = performance.now();
    renderPage(viaNav);
    perf.renders++;
    perf.render += performance.now() - t0;
  }
  function renderPage(viaNav) {
    const d = merged();
    if (!d) return;
    const { v, arg } = route();
    const st = derive(d);
    syncAsk(st);
    recordTimes(st);
    annotate(st);
    noteTransitions(st);
    syncHive(st);
    const html = (tall.matches && v !== 'home' ? hero(st, 'mini') : '') + views[v](st, arg);
    const swap = shownView !== v;
    // Nothing visible changed (only numbers the page rounds away): keep the page as it is.
    if (!swap && html === shownHtml) { chrome(st, v); scheduleRerender(); return; }
    shownHtml = html;
    const apply = () => {
      if (swap) {
        view.innerHTML = '';
        view.appendChild(parse(html));
        view.classList.add('stagger');
        setTimeout(() => view.classList.remove('stagger'), 900);
        window.scrollTo(0, 0);
      } else {
        const det = $('detail'), keep = det ? det.scrollTop : 0;
        const wrap = document.createElement('div'); wrap.appendChild(parse(html));
        morphChildren(view, wrap);
        const nd = $('detail');
        if (nd && nd === det) nd.scrollTop = keep;
      }
      if (v !== shownView) { const c = { home: 'hive', queue: 'queue', sessions: 'agents' }[v]; if (c) post('count:widget.page.' + c); }
      shownView = v;
      chrome(st, v);
      const hero = $('hero');
      if (hero && hero !== observedHero && heroObserver) {
        if (observedHero) heroObserver.unobserve(observedHero);
        heroObserver.observe(hero);
        observedHero = hero;
      }
      layoutHive();
      runMoves();
    };
    if (swap && viaNav && document.startViewTransition) document.startViewTransition(apply); else apply();
    scheduleRerender();
  }
  // Re-render when a "just changed" glow or a landing ends.
  function scheduleRerender() {
    clearTimeout(renderTimer);
    const landing = Math.min(...[...arrive.values()].filter((t) => t > Date.now()), Infinity);
    const at = Math.min(nextExpiry, landing);
    if (isFinite(at)) renderTimer = setTimeout(() => render(false), Math.max(50, at - Date.now() + 30));
  }
  function chrome(st, v) {
    let active = null;
    for (const a of document.querySelectorAll('.item')) {
      if (a.dataset.view === v) { a.setAttribute('aria-current', 'page'); active = a; } else a.removeAttribute('aria-current');
    }
    if (active) { const g = $('nav-glow'); g.style.width = active.offsetWidth + 'px'; g.style.transform = `translate(${active.offsetLeft}px, ${active.offsetTop}px)`; }
    const waiting = st.ready.length + st.asks.length;
    const cs = $('c-sessions');
    cs.hidden = !waiting; cs.textContent = waiting; cs.className = 'badge' + (st.asks.length ? ' bad' : '');
    const cb = $('c-board'), turn = st.asks.length + st.kitten.filter((k) => k.mood === 'question').length + jobsAsking(st).length;
    cb.hidden = !turn; cb.textContent = turn;
    const fails = st.needs.filter((n) => n.tone === 'bad' && n.url).length;
    const cp = $('c-prs');
    cp.hidden = !fails; cp.textContent = fails;
    const cq = $('c-queue'), queued = st.gate ? st.gate.waiting.length : 0;
    if (cq) { cq.hidden = !queued; cq.textContent = queued; }
    document.title = (st.asks.length ? '(?) ' : waiting ? `(${waiting}) ` : '') + 'agentMon';
  }

  // ---------- input: clicks, presses, hover ----------
  function ripple(el, e) {
    if (el instanceof SVGElement || el.classList.contains('cellbox')) return;
    const r = el.getBoundingClientRect();
    const dot = document.createElement('span');
    dot.className = 'ripple';
    dot.style.left = (e.clientX - r.left) + 'px';
    dot.style.top = (e.clientY - r.top) + 'px';
    el.appendChild(dot);
    setTimeout(() => dot.remove(), 650);
  }
  view.addEventListener('click', (e) => {
    const qx = e.target.closest('button.qx');
    if (qx) { e.stopPropagation(); queueAction(qx); return; }
    const tab = e.target.closest('[data-lane]');
    if (tab) { lane = tab.dataset.lane; render(false); return; }
    const pick = e.target.closest('.pick');
    if (pick) { ripple(pick, e); location.hash = '#projects/' + encodeURIComponent(pick.dataset.name); return; }
    if (e.target.closest('a')) return;
    const ask = e.target.closest('[data-ask]');
    if (ask) { openAsk(ask.dataset.ask); return; }
    const f = e.target.closest('[data-pid]');
    if (f && f.dataset.pid && app) {
      ripple(f, e);
      f.classList.add('pressed');
      setTimeout(() => f.classList.remove('pressed'), 380);
      post('focus:' + f.dataset.pid + '|' + (f.dataset.hint || '') + '|' + (f.dataset.sname || ''));
    }
  });
  view.addEventListener('keydown', (e) => {
    if ((e.key === 'Enter' || e.key === ' ') && e.target.matches('[data-ask]')) { e.preventDefault(); openAsk(e.target.dataset.ask); }
  });
  addEventListener('hashchange', () => render(true));

  // ---------- toast ----------
  let toastTimer = 0;
  function toast(text, action) {
    let t = $('toast');
    if (!t) { t = document.createElement('div'); t.id = 'toast'; t.className = 'toast'; document.body.appendChild(t); }
    t.innerHTML = `<span>${esc(text)}</span>${action ? `<button>${esc(action.label)}</button>` : ''}`;
    if (action) t.querySelector('button').addEventListener('click', action.run);
    t.classList.remove('show'); void t.offsetWidth; t.classList.add('show');
    clearTimeout(toastTimer);
    if (!action) toastTimer = setTimeout(() => t.classList.remove('show'), 4200);
  }
  window.agentMonFocused = (ok) => { if (!ok) toast("Couldn't find that session's window"); };
  // After a crash: show exactly what would be sent and ask (the app keeps nothing else back).
  const reports = window.AGENTMON_REPORTS || {};
  window.agentMonCrash = (c) => {
    let box = $('crash');
    if (!c) { if (box) box.remove(); return; }
    if (!box) { box = document.createElement('div'); box.id = 'crash'; box.className = 'crash'; document.body.appendChild(box); }
    box.innerHTML = `<div class="crash-card" role="dialog" aria-labelledby="crash-h">
      <h2 id="crash-h">agentMon crashed last time</h2>
      <p>Send this report to Hails so the bug can be fixed? This is everything it holds. Tokens and keys are taken out.</p>
      <div class="crash-sum">${esc(c.summary)}</div>
      <pre class="crash-log">${esc(c.log)}</pre>
      <div class="crash-acts"><button data-a="crash-drop">Don't send</button><button data-a="crash-always">Always send</button><button class="go" data-a="crash-send">Send</button></div>
    </div>`;
    box.onclick = (e) => {
      const b = e.target.closest('button[data-a]');
      if (!b) return;
      if (b.dataset.a === 'crash-always') reports.always = true;
      box.querySelectorAll('button').forEach((x) => { x.disabled = true; });
      if (b.dataset.a !== 'crash-drop') toast('Sending the crash report');
      post(b.dataset.a + ':' + c.id);
    };
  };
  let staged = '';
  window.agentMonUpdate = (text, isStaged) => {
    if (isStaged) { staged = text; toast(`agentMon ${text} is ready`, { label: 'Restart to update', run: () => post('update-now') }); } else toast(text);
  };

  // ---------- data in ----------
  // The app pushes both tiers in (agentMonSlow once a minute, agentMonLive on every change); nothing polls.
  const fresh = () => { if (covered) staleWhileCovered = true; else render(false); };
  window.agentMonLive = (snapshot) => { live = snapshot; fresh(); };
  window.agentMonMail = (m) => {
    mailbox = m; mailAt = Date.now();
    const b = $('c-mail');
    // Only mail an open Claude session can still read: a Codex conversation that ended never opens its own.
    const open = new Set(m.peers.filter((p) => p.online && p.client === 'claude').map((p) => p.handle));
    const n = m.pending.filter((x) => open.has(x.to) && x.from !== 'codex-todo').length;
    if (b) { b.hidden = !n; b.textContent = n; }
    if (route().v === 'mail') render(true);
  };
  document.addEventListener('click', (e) => {
    const c = e.target.closest('#mail-clear');
    if (!c) return;
    if (c.dataset.armed) { post('mail-clear'); toast('Mailbox cleared; the log stays'); delete c.dataset.armed; }
    else { c.dataset.armed = '1'; c.textContent = 'Sure?'; setTimeout(() => { delete c.dataset.armed; c.textContent = 'Clear mailbox'; }, 4000); }
  });
  window.agentMonTranscript = (r) => { tr = Object.assign(r, { at: Date.now() }); if (route().v === 'read') render(true); };
  window.agentMonHistory = (h) => { hist = h; histAt = Date.now(); if (route().v === 'day') render(true); };
  window.agentMonSlow = (data) => { slow = data; slowStamp = data.generated; fresh(); };
  window.agentMonCovered = (c) => {
    covered = c;
    if (c) return;
    if (staleWhileCovered) { staleWhileCovered = false; render(false); }
    wakeHive();
  };
  function tick() {
    $('clock').textContent = new Date().toLocaleTimeString('en-US', { hour: 'numeric', minute: '2-digit' });
    if (!slow) return;
    const age = ms(slow.generated) / 1000, stale = age > 180;
    const f = $('fresh');
    const html = `<span class="beat ${stale ? 'stale' : ''}"></span><span>${stale ? `data is ${Math.round(age / 60)} min old` : live ? 'live' : `updated <b>${esc(ago(slow.generated))}</b>`}</span>`;
    if (f.innerHTML !== html) f.innerHTML = html;
  }

  // ---------- theme + honeycomb background ----------
  const themes = ['auto', 'light', 'dark'];
  function applyTheme() {
    const t = localStorage.getItem('am-theme') || 'auto';
    const dark = t === 'dark' || (t === 'auto' && matchMedia('(prefers-color-scheme: dark)').matches);
    document.documentElement.dataset.theme = dark ? 'dark' : 'light';
    $('theme').title = 'Theme: ' + t + ' (click to change)';
    H.colors = null;
    H.bg = null;
    wakeHive();
  }
  $('theme').addEventListener('click', () => {
    const t = localStorage.getItem('am-theme') || 'auto';
    localStorage.setItem('am-theme', themes[(themes.indexOf(t) + 1) % 3]);
    document.startViewTransition ? document.startViewTransition(applyTheme) : applyTheme();
  });
  matchMedia('(prefers-color-scheme: dark)').addEventListener('change', applyTheme);
  (function comb() {
    const svg = $('comb'), Rr = 34, w = Rr * Math.sqrt(3);
    svg.innerHTML = `<defs><pattern id="hp" width="${w.toFixed(2)}" height="${(Rr * 3).toFixed(2)}" patternUnits="userSpaceOnUse">
      <path d="M${(w / 2).toFixed(2)} 0 L${w.toFixed(2)} ${Rr / 2} L${w.toFixed(2)} ${Rr * 1.5} L${(w / 2).toFixed(2)} ${Rr * 2} L0 ${Rr * 1.5} L0 ${Rr / 2}Z M${(w / 2).toFixed(2)} ${Rr * 2} V${Rr * 3}"/></pattern></defs>
      <rect width="100%" height="100%" fill="url(#hp)" style="stroke:none"/>`;
  })();

  // ---------- desktop widget (agentMon.exe) ----------
  if (app) {
    document.documentElement.classList.add('app');
    let pinned = !!window.AGENTMON_PINNED;
    const pin = $('w-pin');
    const showPin = () => { pin.setAttribute('aria-pressed', pinned); pin.title = pinned ? 'Always on top (click to release)' : 'Keep on top'; };
    const setPinned = (v) => { pinned = v; showPin(); post('pin:' + (v ? 1 : 0)); };
    showPin();
    pin.addEventListener('click', () => setPinned(!pinned));
    // Dashboard: a setting shows the Expand button; the window grows into the dashboard and back, each with its own place.
    let dash = !!window.AGENTMON_DASH, dashOn = localStorage.getItem('am-dash') === '1';
    const dbtn = $('w-dash');
    const showDash = () => {
      document.documentElement.classList.toggle('dash', dash);
      dbtn.hidden = !dashOn && !dash;
      dbtn.setAttribute('aria-pressed', dash);
      dbtn.title = dash ? 'Back to the widget' : 'Expand into the dashboard';
    };
    const setDash = (v) => { dash = v; showDash(); post('dash:' + (v ? 1 : 0)); render(true); };
    showDash();
    dbtn.addEventListener('click', () => setDash(!dash));
    // Web dashboard push (orchestrate.hails.app): off until turned on; the PC is approved once on the site with a code.
    let webPush = window.AGENTMON_WEBPUSH || { push: false, state: 'off' };
    const webPushHint = () => !webPush.push ? 'orchestrate.hails.app' : webPush.state === 'on' ? webPush.note || 'sending' : webPush.code ? 'approve code ' + webPush.code : webPush.note || 'connecting';
    window.agentMonWebPush = (s) => {
      const was = webPush; webPush = s;
      if (s.push && s.code && s.code !== was.code) toast('Approve this PC on orchestrate.hails.app with code ' + s.code);
      else if (s.push !== was.push) toast(s.push ? 'Web dashboard on: connecting to orchestrate.hails.app' : 'Web dashboard off: nothing is sent');
    };
    setInterval(() => { if (webPush.push) post('webpush:?'); }, 15000);
    // The Mail badge: unread agent mail, checked every 30 s.
    post('mail');
    setInterval(() => post('mail'), 30000);
    $('w-min').addEventListener('click', () => post('min'));
    $('w-close').addEventListener('click', () => post('close'));
    $('grip').addEventListener('mousedown', (e) => { if (e.button === 0) { e.preventDefault(); post('resize:se'); } });
    $('edges').addEventListener('mousedown', (e) => {
      const d = e.target.dataset && e.target.dataset.d;
      if (d && e.button === 0) { e.preventDefault(); e.stopPropagation(); post('resize:' + d); }
    });
    $('topbar').addEventListener('mousedown', (e) => {
      if (e.button === 0 && !e.target.closest('button, a')) { e.preventDefault(); post('drag'); }
    });
    document.addEventListener('click', (e) => {
      const a = e.target.closest('a[target="_blank"]');
      if (a) { e.preventDefault(); post('open:' + a.href); }
    });

    // One picture large; the arrows go through all of them.
  const viewer = document.createElement('dialog');
  viewer.className = 'viewer';
  document.body.appendChild(viewer);
  let seen = '';
  const showPic = (id) => {
    const p = pics.find((x) => x.id === id);
    if (!p) return;
    seen = id;
    viewer.innerHTML = `<img src="/pic/${p.id}" alt="${esc(picName(p))}"><p><b>${esc(picName(p))}</b>${esc(new Date(p.at).toLocaleString([], { weekday: 'short', hour: 'numeric', minute: '2-digit' }))}</p>
      <div><button data-step="-1" aria-label="Newer picture">&larr;</button><button data-step="0">Close</button><button data-step="1" aria-label="Older picture">&rarr;</button></div>`;
    if (!viewer.open) viewer.showModal();
  };
  const stepPic = (by) => {
    const i = pics.findIndex((x) => x.id === seen);
    showPic((pics[(Math.max(i, 0) + by + pics.length) % pics.length] || {}).id);
  };
  viewer.addEventListener('close', () => { viewer.innerHTML = ''; });
  viewer.addEventListener('click', (e) => {
    const b = e.target.closest('button');
    if (b && b.dataset.step !== '0') stepPic(+b.dataset.step);
    else if (b || e.target === viewer) viewer.close();
  });
  viewer.addEventListener('keydown', (e) => {
    if (e.key === 'ArrowLeft' || e.key === 'ArrowRight') stepPic(e.key === 'ArrowLeft' ? -1 : 1);
  });
  document.addEventListener('click', (e) => {
    const b = e.target.closest('[data-pic]');
    if (b) showPic(b.dataset.pic);
  });

  const about = document.createElement('dialog');
    about.className = 'about';
    document.body.appendChild(about);
    const openAbout = () => {
      about.innerHTML = `<img src="/art/mote.webp" alt="Mote, a felted wool bee with round glasses and a scarf"><h2>agentMon</h2><small>${esc(window.AGENTMON_VERSION || '')}</small>
        <p>Every agent on your PC, in one hive.<br>Mote keeps the books.</p><div><a href="https://github.com/Hailey-Ross/hails.agentMon" target="_blank">GitHub</a><button autofocus>Close</button></div>`;
      about.showModal();
    };
    about.addEventListener('click', (e) => { if (e.target === about || e.target.closest('button')) about.close(); });

    // Right-click menu: always on top, window size, theme, refresh, updates, minimize, close.
    const SIZES = [['Compact', 380, 560], ['Tall', 440, 900], ['Wide', 900, 620], ['Full dashboard', 1400, 900]];
    const menu = document.createElement('div');
    menu.className = 'ctx'; menu.hidden = true; menu.setAttribute('role', 'menu');
    document.body.appendChild(menu);
    const closeMenu = () => { menu.hidden = true; };
    const openMenu = (x, y) => {
      const theme = localStorage.getItem('am-theme') || 'auto';
      const iw = innerWidth, ih = innerHeight;
      const item = (act, label, o) => `<button role="menuitem" data-act="${act}" class="${o && o.on ? 'on' : ''}"><i class="${o && o.check ? 'chk' : ''}"></i><span>${label}</span>${o && o.hint ? `<small>${o.hint}</small>` : ''}</button>`;
      menu.innerHTML =
        item('pin', 'Always on top', { check: true, on: pinned }) +
        item('dash-setting', 'Dashboard', { check: true, on: dashOn, hint: 'Expand button' }) +
        item('webpush', 'Web dashboard', { check: true, on: webPush.push, hint: esc(webPushHint()) }) +
        '<hr><div class="ctx-h">Window size</div>' +
        SIZES.map(([n, w, h]) => item('size:' + w + 'x' + h, n, { check: true, on: Math.abs(iw - w) < 12 && Math.abs(ih - h) < 12, hint: w + ' × ' + h })).join('') +
        item('resize', 'Resize by dragging', { hint: 'or the corner grip' }) +
        '<hr><div class="ctx-h">Theme</div>' +
        ['auto', 'light', 'dark'].map((t) => item('theme:' + t, t[0].toUpperCase() + t.slice(1), { check: true, on: theme === t })).join('') +
        (reports.canSend ? '<hr><div class="ctx-h">Reports to Hails</div>' +
          item('rep-always', 'Always send crash reports', { check: true, on: reports.always }) +
          item('rep-usage', 'Share usage counts', { check: true, on: reports.usage, hint: 'weekly, counts only' }) : '') +
        '<hr>' + item('refresh', 'Refresh now') +
        (staged ? item('update-now', 'Restart to update', { hint: esc(staged) }) : item('update-check', 'Check for updates', { hint: esc(window.AGENTMON_VERSION || '') })) +
        item('about', 'About agentMon') + item('min', 'Minimize') + item('close', 'Close agentMon');
      menu.hidden = false;
      const r = menu.getBoundingClientRect();
      menu.style.left = Math.max(4, Math.min(x, iw - r.width - 4)) + 'px';
      menu.style.top = Math.max(4, Math.min(y, ih - r.height - 4)) + 'px';
      menu.classList.remove('pop'); void menu.offsetWidth; menu.classList.add('pop');
    };
    document.addEventListener('contextmenu', (e) => { e.preventDefault(); openMenu(e.clientX, e.clientY); });
    document.addEventListener('mousedown', (e) => { if (!menu.hidden && !menu.contains(e.target)) closeMenu(); }, true);
    addEventListener('keydown', (e) => { if (e.key === 'Escape') closeMenu(); });
    addEventListener('blur', closeMenu);
    menu.addEventListener('click', (e) => {
      const b = e.target.closest('button[data-act]');
      if (!b) return;
      const act = b.dataset.act;
      closeMenu();
      if (act === 'pin') setPinned(!pinned);
      else if (act === 'webpush') post('webpush:' + (webPush.push ? 0 : 1));
      else if (act === 'dash-setting') {
        dashOn = !dashOn; localStorage.setItem('am-dash', dashOn ? '1' : '0');
        if (!dashOn && dash) setDash(false); else showDash();
        toast(dashOn ? 'Dashboard on: use the Expand button at the top' : 'Dashboard off');
      }
      else if (act.startsWith('size:')) post(act);
      else if (act === 'resize') post('resize:se');
      else if (act.startsWith('theme:')) { localStorage.setItem('am-theme', act.slice(6)); applyTheme(); }
      else if (act === 'about') openAbout();
      else if (act === 'refresh') { post('refresh'); toast('Refreshing'); }
      else if (act === 'update-check') { post('update-check'); toast('Checking for updates'); }
      else if (act === 'rep-always') { reports.always = !reports.always; post('reports-always:' + (reports.always ? 1 : 0)); toast(reports.always ? 'Crash reports will be sent without asking' : 'agentMon will ask before sending a crash report'); }
      else if (act === 'rep-usage') { reports.usage = !reports.usage; post('reports-usage:' + (reports.usage ? 1 : 0)); toast(reports.usage ? 'Usage counts on: sent once a week, numbers only' : 'Usage counts off'); }
      else post(act);
    });
  }
  $('fresh').addEventListener('click', () => { if (app) { post('refresh'); toast('Refreshing'); } });

  applyTheme();
  tick();
  // The app pushes the data; ask for the latest once.
  post('ready');
  setInterval(tick, 1000);
  setInterval(() => render(false), 20000);
  // Once a minute: how much of that minute the hive's frames and the page rebuilds took (perf.txt).
  setInterval(() => {
    post(`perf:frames ${perf.frames} draw ${perf.draw.toFixed(0)} ms, renders ${perf.renders} render ${perf.render.toFixed(0)} ms, focus ${document.hasFocus()}, cells ${H.cells.length}`);
    Object.assign(perf, { frames: 0, draw: 0, renders: 0, render: 0 });
  }, 60000);
  scheduleForager();
  addEventListener('resize', () => { const d = merged(); if (d) chrome(derive(d), shownView); });
})();
