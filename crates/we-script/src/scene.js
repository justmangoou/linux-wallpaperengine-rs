// Scene scripting runtime: vector types, layers, engine/input globals and the per-frame driver.
'use strict';
(function (g) {
  function num(v, d) { return typeof v === 'number' && !isNaN(v) ? v : d; }
  // arrays ([x, y, z]) are accepted wherever an {x, y, z} object is
  function obj(x) { return Array.isArray(x) ? { x: x[0], y: x[1], z: x[2], w: x[3] } : x; }

  class Vec2 {
    constructor(x, y) {
      x = obj(x);
      if (x && typeof x === 'object') { this.x = num(x.x, 0); this.y = num(x.y, 0); }
      else if (typeof x === 'string') { const p = x.trim().split(/\s+/).map(Number); this.x = num(p[0], 0); this.y = num(p[1], num(p[0], 0)); }
      else { this.x = num(x, 0); this.y = y === undefined ? num(x, 0) : num(y, 0); }
    }
    copy() { return new Vec2(this.x, this.y); }
    length() { return Math.hypot(this.x, this.y); }
    lengthSqr() { return this.x * this.x + this.y * this.y; }
    normalize() { const l = this.length(); return l > 0 ? new Vec2(this.x / l, this.y / l) : new Vec2(0, 0); }
    add(o) { return typeof o === 'number' ? new Vec2(this.x + o, this.y + o) : new Vec2(this.x + o.x, this.y + o.y); }
    subtract(o) { return typeof o === 'number' ? new Vec2(this.x - o, this.y - o) : new Vec2(this.x - o.x, this.y - o.y); }
    multiply(o) { return typeof o === 'number' ? new Vec2(this.x * o, this.y * o) : new Vec2(this.x * o.x, this.y * o.y); }
    divide(o) { return typeof o === 'number' ? new Vec2(this.x / o, this.y / o) : new Vec2(this.x / o.x, this.y / o.y); }
    dot(o) { return this.x * o.x + this.y * o.y; }
    negate() { return new Vec2(-this.x, -this.y); }
    abs() { return new Vec2(Math.abs(this.x), Math.abs(this.y)); }
    round() { return new Vec2(Math.round(this.x), Math.round(this.y)); }
    floor() { return new Vec2(Math.floor(this.x), Math.floor(this.y)); }
    ceil() { return new Vec2(Math.ceil(this.x), Math.ceil(this.y)); }
    min(o) { return new Vec2(Math.min(this.x, o.x), Math.min(this.y, o.y)); }
    max(o) { return new Vec2(Math.max(this.x, o.x), Math.max(this.y, o.y)); }
    equals(o) { return !!o && this.x === o.x && this.y === o.y; }
    mix(o, t) { return new Vec2(this.x + (o.x - this.x) * t, this.y + (o.y - this.y) * t); }
    static mix(a, b, t) { return a.mix(b, t); }
    static lerp(a, b, t) { return a.mix(b, t); }
    toString() { return this.x + ' ' + this.y; }
  }

  class Vec3 {
    constructor(x, y, z) {
      x = obj(x);
      if (x && typeof x === 'object') { this.x = num(x.x, 0); this.y = num(x.y, 0); this.z = num(x.z, 0); }
      else if (typeof x === 'string') { const p = x.trim().split(/\s+/).map(Number); this.x = num(p[0], 0); this.y = num(p[1], num(p[0], 0)); this.z = num(p[2], num(p[0], 0)); }
      else if (y === undefined) { this.x = this.y = this.z = num(x, 0); }
      else { this.x = num(x, 0); this.y = num(y, 0); this.z = num(z, 0); }
    }
    get r() { return this.x; } set r(v) { this.x = v; }
    get g() { return this.y; } set g(v) { this.y = v; }
    get b() { return this.z; } set b(v) { this.z = v; }
    get xy() { return new Vec2(this.x, this.y); }
    copy() { return new Vec3(this.x, this.y, this.z); }
    length() { return Math.hypot(this.x, this.y, this.z); }
    lengthSqr() { return this.x * this.x + this.y * this.y + this.z * this.z; }
    normalize() { const l = this.length(); return l > 0 ? new Vec3(this.x / l, this.y / l, this.z / l) : new Vec3(0, 0, 0); }
    add(o) { return typeof o === 'number' ? new Vec3(this.x + o, this.y + o, this.z + o) : new Vec3(this.x + o.x, this.y + o.y, this.z + o.z); }
    subtract(o) { return typeof o === 'number' ? new Vec3(this.x - o, this.y - o, this.z - o) : new Vec3(this.x - o.x, this.y - o.y, this.z - o.z); }
    multiply(o) { return typeof o === 'number' ? new Vec3(this.x * o, this.y * o, this.z * o) : new Vec3(this.x * o.x, this.y * o.y, this.z * o.z); }
    divide(o) { return typeof o === 'number' ? new Vec3(this.x / o, this.y / o, this.z / o) : new Vec3(this.x / o.x, this.y / o.y, this.z / o.z); }
    dot(o) { return this.x * o.x + this.y * o.y + this.z * o.z; }
    cross(o) { return new Vec3(this.y * o.z - this.z * o.y, this.z * o.x - this.x * o.z, this.x * o.y - this.y * o.x); }
    negate() { return new Vec3(-this.x, -this.y, -this.z); }
    abs() { return new Vec3(Math.abs(this.x), Math.abs(this.y), Math.abs(this.z)); }
    round() { return new Vec3(Math.round(this.x), Math.round(this.y), Math.round(this.z)); }
    floor() { return new Vec3(Math.floor(this.x), Math.floor(this.y), Math.floor(this.z)); }
    ceil() { return new Vec3(Math.ceil(this.x), Math.ceil(this.y), Math.ceil(this.z)); }
    min(o) { return new Vec3(Math.min(this.x, o.x), Math.min(this.y, o.y), Math.min(this.z, o.z)); }
    max(o) { return new Vec3(Math.max(this.x, o.x), Math.max(this.y, o.y), Math.max(this.z, o.z)); }
    equals(o) { return !!o && this.x === o.x && this.y === o.y && this.z === o.z; }
    mix(o, t) { return new Vec3(this.x + (o.x - this.x) * t, this.y + (o.y - this.y) * t, this.z + (o.z - this.z) * t); }
    static mix(a, b, t) { return a.mix(b, t); }
    static lerp(a, b, t) { return a.mix(b, t); }
    toString() { return this.x + ' ' + this.y + ' ' + this.z; }
  }

  class Vec4 {
    constructor(x, y, z, w) {
      x = obj(x);
      if (x && typeof x === 'object') { this.x = num(x.x, 0); this.y = num(x.y, 0); this.z = num(x.z, 0); this.w = num(x.w, 0); }
      else if (y === undefined) { this.x = this.y = this.z = this.w = num(x, 0); }
      else { this.x = num(x, 0); this.y = num(y, 0); this.z = num(z, 0); this.w = num(w, 0); }
    }
    copy() { return new Vec4(this.x, this.y, this.z, this.w); }
    length() { return Math.hypot(this.x, this.y, this.z, this.w); }
    add(o) { return new Vec4(this.x + o.x, this.y + o.y, this.z + o.z, this.w + o.w); }
    subtract(o) { return new Vec4(this.x - o.x, this.y - o.y, this.z - o.z, this.w - o.w); }
    multiply(o) { return typeof o === 'number' ? new Vec4(this.x * o, this.y * o, this.z * o, this.w * o) : new Vec4(this.x * o.x, this.y * o.y, this.z * o.z, this.w * o.w); }
    toString() { return this.x + ' ' + this.y + ' ' + this.z + ' ' + this.w; }
  }

  g.Vec2 = Vec2; g.Vec3 = Vec3; g.Vec4 = Vec4;
  g.WEMath = {
    PI: Math.PI, deg2rad: Math.PI / 180, rad2deg: 180 / Math.PI,
    mix(a, b, t) { return a + (b - a) * t; },
    smoothStep(a, b, x) { const t = Math.min(1, Math.max(0, (x - a) / (b - a))); return t * t * (3 - 2 * t); },
    clamp(x, a, b) { return Math.min(b, Math.max(a, x)); },
    fract(x) { return x - Math.floor(x); },
  };

  // ---- engine / input -------------------------------------------------------------------------
  const timers = [];
  let timerId = 1;
  // buffers handed out by engine.registerAudioBuffers; the host fills them every frame from the 64-band spectrum
  const audioBuffers = [];
  g.__audioWanted = function () { return audioBuffers.length > 0; };
  g.__audioSet = function (left, right) {
    for (const o of audioBuffers) {
      const n = o.left.length;
      const group = Math.max(1, Math.floor(left.length / n));
      for (let i = 0; i < n; i++) {
        let a = 0, b = 0;
        for (let j = 0; j < group; j++) { a += left[i * group + j] || 0; b += right[i * group + j] || 0; }
        o.left[i] = a / group; o.right[i] = b / group; o.average[i] = (a + b) / (2 * group);
      }
    }
  };
  const cursor = { world: new Vec3(), screen: new Vec2(), left: false, right: false };
  g.engine = {
    frametime: 1 / 30, runtime: 0, timeOfDay: 0.5,
    userProperties: {},   // the wallpaper's current user properties, kept up to date by `__userProps`
    screenResolution: new Vec2(1920, 1080), canvasSize: new Vec2(1920, 1080),
    isWallpaper() { return true; }, isScreensaver() { return false; }, isRunningInEditor() { return false; },
    isPortrait() { return false; }, isLandscape() { return true; },
    openUserShortcut() {},
    registerAudioBuffers(n) {
      const o = { average: new Float32Array(n), left: new Float32Array(n), right: new Float32Array(n) };
      audioBuffers.push(o);
      return o;
    },
    AUDIO_RESOLUTION_16: 16, AUDIO_RESOLUTION_32: 32, AUDIO_RESOLUTION_64: 64,
    setTimeout(fn, ms) {
      const id = timerId++;
      timers.push({ id, due: g.engine.runtime + (ms || 0) / 1000, fn, every: 0 });
      return function () { const i = timers.findIndex((t) => t.id === id); if (i >= 0) timers.splice(i, 1); };
    },
    setInterval(fn, ms) {
      const id = timerId++;
      timers.push({ id, due: g.engine.runtime + (ms || 0) / 1000, fn, every: Math.max(1, ms || 1) / 1000 });
      return function () { const i = timers.findIndex((t) => t.id === id); if (i >= 0) timers.splice(i, 1); };
    },
  };
  g.input = {
    get cursorWorldPosition() { return cursor.world.copy(); },
    get cursorScreenPosition() { return cursor.screen.copy(); },
    get cursorLeftDown() { return cursor.left; },
    get cursorRightDown() { return cursor.right; },
  };
  g.shared = {};
  const store = new Map();
  let storeDirty = false;
  g.localStorage = {
    LOCATION_SCREEN: 0, LOCATION_GLOBAL: 1,
    get(k) { return store.has(k) ? store.get(k) : undefined; },
    set(k, v) { store.set(k, v); storeDirty = true; },
    delete(k) { if (store.delete(k)) storeDirty = true; },
    clear() { if (store.size) { store.clear(); storeDirty = true; } },
  };
  // persistence hooks for the host: load a saved JSON object; dump it again once something changed ('' otherwise)
  g.__lsLoad = function (json) {
    store.clear();
    const o = JSON.parse(json);
    // vectors are saved as plain {x, y, z} objects: bring them back as vectors so scripts can call their methods
    const revive = (v) => {
      if (!v || typeof v !== 'object' || Array.isArray(v)) return v;
      const ks = Object.keys(v).sort().join('');
      const nums = Object.values(v).every((n) => typeof n === 'number');
      if (!nums) return v;
      if (ks === 'xy') return new Vec2(v);
      if (ks === 'xyz') return new Vec3(v);
      if (ks === 'wxyz') return new Vec4(v);
      return v;
    };
    for (const k of Object.keys(o)) store.set(k, revive(o[k]));
    storeDirty = false;
  };
  g.__soundCmds = function () {
    if (!soundCmds.length) return '';
    return JSON.stringify(soundCmds.splice(0));
  };
  g.__lsDump = function () {
    if (!storeDirty) return '';
    storeDirty = false;
    return JSON.stringify(Object.fromEntries(store));
  };
  g.console = { log() {}, warn() {}, error() {}, info() {}, debug() {} };

  g.__overrides = g.__overrides || {};
  g.createScriptProperties = function () {
    const props = {};
    const b = {};
    for (const kind of ['Slider', 'Checkbox', 'Combo', 'Text', 'Color', 'File', 'Directory', 'SceneTexture', 'TextInput']) {
      b['add' + kind] = function (o) {
        let v = (o.name in g.__overrides) ? g.__overrides[o.name] : o.value;
        if (kind === 'Color' && typeof v === 'string') v = new Vec3(v);
        props[o.name] = v;
        return b;
      };
    }
    b.finish = function () { return props; };
    return b;
  };

  // ---- layers ---------------------------------------------------------------------------------
  const layers = new Map();   // id -> Layer
  const byName = new Map();
  const animCmds = [];        // [layer id, constant name, 'play'|'stop'|'pause'] for the host
  const animState = new Map();
  function animation(id, prop) {
    const key = id + ':' + prop;
    if (!animState.has(key)) {
      const st = { playing: false };
      const cmd = (c, playing) => () => { st.playing = playing; animCmds.push([id, prop, c]); };
      animState.set(key, { ...nullAnim, play: cmd('play', true), stop: cmd('stop', false), pause: cmd('pause', false), isPlaying() { return st.playing; } });
    }
    return animState.get(key);
  }
  const soundCmds = [];       // [object id, 'play'|'pause'|'stop'|'volume', value] for the host
  const dirty = new Map();    // "id:prop" -> [layer, prop]
  const nullAnim = { play() {}, stop() {}, pause() {}, isPlaying() { return false; }, setFrame() {}, getFrame() { return 0; }, frameCount: 0, rate: 1, name: '', duration: 0 };
  const as3 = (v) => (v instanceof Vec3 ? v.copy() : typeof v === 'number' ? new Vec3(v) : new Vec3(v));

  class Layer {
    constructor(init) {
      this.id = init.id; this.name = init.name; this._parent = init.parent;
      this._origin = new Vec3(init.origin[0], init.origin[1], init.origin[2]);
      this._scale = new Vec3(init.scale[0], init.scale[1], init.scale[2]);
      this._angles = new Vec3(init.angles[0], init.angles[1], init.angles[2]);
      this._size = new Vec2(init.size[0], init.size[1]);
      this._visible = init.visible; this._alpha = init.alpha;
      this._color = new Vec3(init.color[0], init.color[1], init.color[2]);
      this._snd = init.sound || null;   // sound objects: { playing, volume }
    }
    _mark(p) { dirty.set(this.id + ':' + p, [this, p]); }
    get origin() { return this._origin.copy(); }
    set origin(v) { const n = as3(v); if (!n.equals(this._origin)) { this._origin = n; this._mark('origin'); } }
    get scale() { return this._scale.copy(); }
    set scale(v) { const n = as3(v); if (!n.equals(this._scale)) { this._scale = n; this._mark('scale'); } }
    get angles() { return this._angles.copy(); }
    set angles(v) { const n = as3(v); if (!n.equals(this._angles)) { this._angles = n; this._mark('angles'); } }
    get size() { return this._size.copy(); }
    get visible() { return this._visible; }
    set visible(v) { v = !!v; if (v !== this._visible) { this._visible = v; this._mark('visible'); } }
    get alpha() { return this._alpha; }
    set alpha(v) { v = +v; if (v !== this._alpha) { this._alpha = v; this._mark('alpha'); } }
    get color() { return this._color.copy(); }
    set color(v) { const n = as3(v); if (!n.equals(this._color)) { this._color = n; this._mark('color'); } }
    getParent() { return this._parent != null ? layers.get(this._parent) || null : null; }
    // `thisObject.getAnimation()` inside a script bound to a shader constant: the constant's keyframe animation
    getAnimation() { return this._animProp ? animation(this.id, this._animProp) : nullAnim; }
    getTextureAnimation() { return nullAnim; }
    getEffect() { return null; }
    getEffectCount() { return 0; }
    play() { if (this._snd) { this._snd.playing = true; soundCmds.push([this.id, 'play', 0]); } }
    stop() { if (this._snd) { this._snd.playing = false; soundCmds.push([this.id, 'stop', 0]); } }
    pause() { if (this._snd) { this._snd.playing = false; soundCmds.push([this.id, 'pause', 0]); } }
    isPlaying() { return this._snd ? this._snd.playing : false; }
    get volume() { return this._snd ? this._snd.volume : 1; }
    set volume(v) { if (this._snd) { this._snd.volume = +v; soundCmds.push([this.id, 'volume', +v]); } }
    getBoneTransform() { return new Vec3(); }
  }
  g.__Layer = Layer;

  g.thisScene = {
    getLayer(k) { return (typeof k === 'number' ? layers.get(k) : byName.get(k)) || null; },
    enumerateLayers() { return Array.from(layers.values()); },
    getInitialLayerConfig() { return null; },
    get bloom() { return false; }, set bloom(_) {},
    get clearColor() { return new Vec3(); }, set clearColor(_) {},
  };
  g.thisLayer = null;
  g.thisObject = null;

  const scripts = [];
  let errors = [];
  function fail(s, where, e) {
    if (!s.failed) { s.failed = true; errors.push((s.label || '?') + ' ' + where + ': ' + (e && e.message || e)); }
  }

  g.__addLayer = function (init) {
    const l = new Layer(init);
    layers.set(l.id, l);
    if (!byName.has(l.name)) byName.set(l.name, l);
  };

  // What `thisObject` / `thisLayer` mean inside the module bound to `layer.prop`. Every module gets its own as a
  // module-level constant, so callbacks that run later (timers, media events) still refer to their own layer.
  // A script on something that is not a layer property (a shader constant of an effect) sees its owner, with
  // `getAnimation()` bound to that constant.
  const bindings = new Map();
  // a constant's components <-> the value a script sees (number, Vec2/3/4)
  function fromParts(a) {
    if (!Array.isArray(a) || !a.length) return undefined;
    return a.length === 1 ? a[0] : a.length === 2 ? new Vec2(a[0], a[1]) : a.length === 3 ? new Vec3(a[0], a[1], a[2]) : new Vec4(a[0], a[1], a[2], a[3]);
  }
  function toParts(v) {
    if (typeof v === 'boolean') return [v ? 1 : 0];
    if (typeof v === 'number') return [v];
    if (v instanceof Vec2) return [v.x, v.y];
    if (v instanceof Vec3) return [v.x, v.y, v.z];
    if (v instanceof Vec4) return [v.x, v.y, v.z, v.w];
    if (Array.isArray(v)) return v.map(Number);
    return null;
  }
  g.__scriptLayer = function (id, prop) {
    const key = id + ':' + prop;
    if (!bindings.has(key)) {
      const layer = layers.get(id);
      bindings.set(key, !layer ? null : ('_' + prop) in layer ? layer : Object.create(layer, { _animProp: { value: prop } }));
    }
    return bindings.get(key);
  };

  // Register a script module bound to `layer.prop`; runs init(value).
  g.__addScript = function (id, prop, ns, label) {
    const layer = layers.get(id);
    if (!layer) return;
    const own = ('_' + prop) in layer;
    const bound = g.__scriptLayer(id, prop);
    const s = { layer: bound, prop, ns, label: label || (id + '.' + prop), failed: false, drag: false, own };
    // a shader constant: its value lives here, `update(value)` replaces it every frame
    if (!own) { s.cv = fromParts(g.__initial); s.sent = null; }
    scripts.push(s);
    g.thisLayer = g.thisObject = bound;
    if (typeof ns.init === 'function' && (own || s.cv !== undefined)) {
      try {
        const r = ns.init(own ? layer[prop] : s.cv);
        if (r !== undefined) { if (own) layer[prop] = r; else s.cv = r; }
      } catch (e) { fail(s, 'init', e); }
    }
  };

  // Media events (`mediaPropertiesChanged` ...). `thumbnail` is true only when the cover changed.
  g.MediaPlaybackEvent = { PLAYBACK_STOPPED: 0, PLAYBACK_PLAYING: 1, PLAYBACK_PAUSED: 2 };
  const MEDIA_FNS = ['mediaPropertiesChanged', 'mediaPlaybackChanged', 'mediaTimelineChanged', 'mediaThumbnailChanged'];
  g.__mediaWanted = () => scripts.some((s) => MEDIA_FNS.some((f) => typeof s.ns[f] === 'function'));
  g.__media = function (json) {
    const m = JSON.parse(json);
    g.engine.runtime = m.rt;   // timers set by the handlers count from now
    const colors = () => ({
      primaryColor: new Vec3(0.12, 0.12, 0.12), secondaryColor: new Vec3(0, 0, 0),
      tertiaryColor: new Vec3(0.25, 0.25, 0.25), highContrastColor: new Vec3(1, 1, 1),
    });
    for (const s of scripts) {
      g.thisLayer = g.thisObject = s.layer;
      const call = (name, ev) => {
        const fn = s.ns[name];
        if (typeof fn !== 'function') return;
        try { fn(ev); } catch (e) { fail(s, name, e); }
      };
      if (m.metadata) {
        call('mediaPropertiesChanged', { title: m.title, artist: m.artist, albumTitle: m.album });
        call('mediaPlaybackChanged', { state: m.state });
      }
      call('mediaTimelineChanged', { position: m.position, duration: m.duration });
      if (m.thumbnail) call('mediaThumbnailChanged', { hasThumbnail: m.hasThumbnail, ...colors() });
    }
  };
  g.__animCmds = function () {
    if (!animCmds.length) return '';
    return JSON.stringify(animCmds.splice(0));
  };

  g.__userProps = function (json) {
    const changed = JSON.parse(json);
    Object.assign(g.engine.userProperties, changed);
    for (const s of scripts) {
      if (typeof s.ns.applyUserProperties !== 'function') continue;
      g.thisLayer = g.thisObject = s.layer;
      try { s.ns.applyUserProperties(changed); } catch (e) { fail(s, 'applyUserProperties', e); }
    }
  };

  function hit(layer, p) {
    const sx = Math.abs(layer._size.x * layer._scale.x) / 2, sy = Math.abs(layer._size.y * layer._scale.y) / 2;
    if (sx === 0 && sy === 0) return false;
    return Math.abs(p.x - layer._origin.x) <= sx && Math.abs(p.y - layer._origin.y) <= sy;
  }

  // events: [[kind, worldX, worldY, screenX, screenY], ...] kind 0 move, 1 down, 2 up
  g.__tick = function (json) {
    const a = JSON.parse(json);
    const rt = a.rt, dt = a.dt, cx = a.cursor[0], cy = a.cursor[1], sx = a.screenCursor[0], sy = a.screenCursor[1];
    const screenW = a.screen[0], screenH = a.screen[1], events = a.events;
    const e = g.engine;
    e.runtime = rt; e.frametime = dt;
    e.screenResolution = new Vec2(screenW, screenH);
    cursor.world = new Vec3(cx, cy, 0); cursor.screen = new Vec2(sx, sy);
    for (const ev of events) {
      const [kind, wx, wy, px, py] = ev;
      cursor.world = new Vec3(wx, wy, 0); cursor.screen = new Vec2(px, py);
      if (kind === 1) cursor.left = true; else if (kind === 2) cursor.left = false;
      const name = kind === 1 ? 'cursorDown' : kind === 2 ? 'cursorUp' : 'cursorMove';
      for (const s of scripts) {
        const fn = s.ns[name];
        if (typeof fn !== 'function') continue;
        g.thisLayer = g.thisObject = s.layer;
        // down/up/move reach a layer when the cursor is over it (or while it is being dragged)
        if (kind === 1 && !hit(s.layer, cursor.world)) continue;
        try { fn({ worldPosition: new Vec3(wx, wy, 0), screenPosition: new Vec2(px, py), button: 0 }); } catch (x) { fail(s, name, x); }
      }
    }
    cursor.world = new Vec3(cx, cy, 0); cursor.screen = new Vec2(sx, sy);
    for (let i = 0; i < timers.length; i++) {
      const t = timers[i];
      if (t.due <= rt) {
        if (t.every > 0) t.due = rt + t.every; else { timers.splice(i, 1); i--; }
        try { t.fn(); } catch (x) { errors.push('timer: ' + (x && x.message || x)); }
      }
    }
    const out = [];
    for (const s of scripts) {
      if (s.own || typeof s.ns.update !== 'function' || s.cv === undefined) continue;
      g.thisLayer = g.thisObject = s.layer;
      try {
        const r = s.ns.update(s.cv);
        if (r !== undefined && r !== null) s.cv = r;
        const parts = toParts(s.cv);
        const key = parts && parts.join(',');
        if (parts && parts.length && parts.every(Number.isFinite) && key !== s.sent) { s.sent = key; out.push([s.layer.id, s.prop, parts]); }
      } catch (x) { fail(s, 'update', x); }
    }
    for (const s of scripts) {
      if (!s.own || typeof s.ns.update !== 'function') continue;
      g.thisLayer = g.thisObject = s.layer;
      try {
        const r = s.ns.update(s.layer[s.prop]);
        if (r !== undefined && r !== null) s.layer[s.prop] = r;
      } catch (x) { fail(s, 'update', x); }
    }
    for (const [, [l, p]] of dirty) {
      const v = l['_' + p];
      out.push([l.id, p, v instanceof Vec3 ? [v.x, v.y, v.z] : typeof v === 'boolean' ? [v ? 1 : 0] : [v]]);
    }
    dirty.clear();
    const errs = errors; errors = [];
    return JSON.stringify({ changes: out, errors: errs });
  };
})(globalThis);
