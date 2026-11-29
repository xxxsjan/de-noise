/**
 * 音频流水线前端层（插件链架构）
 *
 * 管线结构：
 *   Source(输入设备) → Processor 插件链 → Sink(输出设备)
 *   每个处理器的输出即下一个处理器的输入
 *
 * 后端：Rust pipeline 模块（Source/Processor/Sink 插件串联）
 * 前端：插件链编辑 + invoke 调用 + 状态轮询
 */
import { invoke } from "@tauri-apps/api/core";
import { reactive, readonly } from "vue";

const PREFS_KEY = "de-noise.pipeline.config";

/** 默认管线：输入 → 音平表 → 自动增益 → 音平表 → 降噪 → 噪声门 → 音平表 → 输出 */
function defaultConfig() {
  return {
    audioProcessingOn: false,
    nodes: [
      { kind: "input_device", id: "source-0", enabled: true, params: {}, options: { device_id: "" } },
      { kind: "level_meter", id: "level_meter-0", enabled: true, params: {}, options: {} },
      { kind: "agc", id: "agc-0", enabled: true, params: { target_db: -30, speed: 0.15 }, options: {} },
      { kind: "level_meter", id: "level_meter-1", enabled: true, params: {}, options: {} },
      { kind: "denoise", id: "denoise-0", enabled: true, params: { model: 0, strength: 1.0 }, options: {} },
      {
        kind: "noise_gate",
        id: "noise_gate-0",
        enabled: true,
        params: {
          close_threshold: -32,
          open_threshold: -26,
          attack_time: 25,
          hold_time: 200,
          release_time: 150,
        },
        options: {},
      },
      { kind: "level_meter", id: "level_meter-2", enabled: true, params: {}, options: {} },
      { kind: "output_device", id: "sink-0", enabled: true, params: {}, options: { device_id: "" } },
    ],
  };
}

const state = reactive({
  config: defaultConfig(),
  /** 插件注册表（后端提供） */
  plugins: [],
  /** 设备列表 */
  inputDevices: [],
  outputDevices: [],
  /** 运行状态 */
  running: false,
  /** DeepFilterNet3 DLL 是否可用 */
  deepfilterAvailable: false,
  /** 实际生效的降噪模型状态 { requested, actual, fallback } */
  denoiseStatus: { requested: "", actual: "", fallback: false },
});

const stats = reactive({
  framesProcessed: 0,
  drops: 0,
  latencyMs: 0,
  inputDb: -60,
  outputDb: -60,
  nrDb: 0,
  processorCount: 0,
});

let statsTimer = 0;
let spectrumTimer = 0;
let meterTimer = 0;

// ── 启停提示音（WebAudio 纯合成，无需外部音频文件）──
// 移植自 PureVox 的 soft（柔和）预设：两个正弦音，开始上行、停止反序。
// 参数（时长 / 衰减时间常数 / 峰值）与 PureVox src/cues.rs 保持一致。
let _beepCtx = null;
const CUE_PEAK = 0.6;
/** 两个音的频率（开始顺序；停止时反序） */
const CUE_NOTES_HZ = [587.33, 880.0]; // D5 → A5
/** 每个位置上的持续时间与指数衰减时间常数（秒） */
const CUE_SHAPES = [
  { dur: 0.07, tau: 0.04 },
  { dur: 0.08, tau: 0.045 },
];
const CUE_ATTACK = 0.004;

/**
 * 播放柔和提示音（单例 AudioContext，用户手势内调用不会被 autoplay 拦截）
 * @param {boolean} reverse true = 停止音（880 → 587.33），false = 开始音（587.33 → 880）
 */
function playSoftCue(reverse = false) {
  try {
    const AC = window.AudioContext || window.webkitAudioContext;
    if (!AC) return;
    if (!_beepCtx) _beepCtx = new AC();
    if (_beepCtx.state === "suspended") _beepCtx.resume().catch(() => {});

    const ctx = _beepCtx;
    const freqs = reverse ? [...CUE_NOTES_HZ].reverse() : CUE_NOTES_HZ;
    let cursor = ctx.currentTime;

    freqs.forEach((freq, i) => {
      const { dur, tau } = CUE_SHAPES[i];
      const t0 = cursor;
      cursor += dur;

      const osc = ctx.createOscillator();
      osc.type = "sine";
      osc.frequency.setValueAtTime(freq, t0);

      // 4ms 线性起音 + 以 tau 为时间常数的指数衰减（无咔哒）
      const gain = ctx.createGain();
      gain.gain.setValueAtTime(0, t0);
      gain.gain.linearRampToValueAtTime(CUE_PEAK, t0 + CUE_ATTACK);
      gain.gain.setTargetAtTime(0, t0 + CUE_ATTACK, tau);

      osc.connect(gain);
      gain.connect(ctx.destination);
      osc.start(t0);
      osc.stop(t0 + dur + 0.005);
    });
  } catch (e) {
    console.warn("[pipeline] 提示音播放失败", e);
  }
}

/** 开始降噪：上行柔和双音 */
function playStartSound() {
  playSoftCue(false);
}

/** 暂停/停止降噪：同一组音反序播放 */
function playStopSound() {
  playSoftCue(true);
}

// ── 工具 ────────────────────────────────────────────────────

/** 深拷贝配置（reactive 对象不能直接 structuredClone） */
function cloneConfig(cfg) {
  return JSON.parse(JSON.stringify(cfg));
}

/** 生成不冲突的实例 ID */
function uniqueId(base, existing) {
  const used = new Set(existing.map((p) => p.id));
  if (!used.has(base)) return base;
  let i = 1;
  while (used.has(`${base}-${i}`)) i += 1;
  return `${base}-${i}`;
}

/** 按插件类型取默认参数 */
function defaultParams(kind) {
  const desc = state.plugins.find((p) => p.kind === kind);
  const params = {};
  for (const spec of desc?.params || []) {
    params[spec.key] = spec.default;
  }
  return params;
}

// ── 持久化 ──────────────────────────────────────────────────

function persist() {
  try {
    localStorage.setItem(PREFS_KEY, JSON.stringify(cloneConfig(state.config)));
  } catch {}
}

/** 插件实例的角色（source / sink / processor） */
function roleOf(kind) {
  const desc = state.plugins.find((p) => p.kind === kind);
  if (desc?.role) return desc.role;
  if (kind === "input_device") return "source";
  if (kind === "output_device" || kind === "monitor") return "sink";
  return "processor";
}

/** 链首是否是 source */
function firstNodeIsSource() {
  const nodes = state.config.nodes;
  return nodes.length > 0 && roleOf(nodes[0].kind) === "source";
}

/** 链尾是否是 sink */
function lastNodeIsSink() {
  const nodes = state.config.nodes;
  return nodes.length > 0 && roleOf(nodes[nodes.length - 1].kind) === "sink";
}

/** 判断某个索引的节点是否被锁定（链首 source 或链尾 sink 不可删除/移动） */
function isLockedNode(idx) {
  const nodes = state.config.nodes;
  if (idx < 0 || idx >= nodes.length) return false;
  // 链首锁定（如果是 source）
  if (idx === 0 && roleOf(nodes[0].kind) === "source") return true;
  // 链尾锁定（如果是 sink）
  if (idx === nodes.length - 1 && roleOf(nodes[nodes.length - 1].kind) === "sink") return true;
  return false;
}

/** 添加新节点时的插入位置：始终插入到最后一个 sink 之前 */
function insertPosition() {
  const nodes = state.config.nodes;
  // 从后往前找第一个 sink
  for (let i = nodes.length - 1; i >= 0; i--) {
    if (roleOf(nodes[i].kind) === "sink") return i;
  }
  // 没有 sink，就追加到末尾
  return nodes.length;
}

function normalizeNode(p) {
  return {
    kind: p.kind,
    id: p.id,
    enabled: p.enabled !== false,
    params: { ...(p.params || {}) },
    options: { ...(p.options || {}) },
  };
}

function restore() {
  try {
    const raw = localStorage.getItem(PREFS_KEY);
    if (!raw) return;
    const saved = JSON.parse(raw);
    const cfg = defaultConfig();
    cfg.audioProcessingOn = !!saved.audioProcessingOn;

    if (Array.isArray(saved.nodes)) {
      cfg.nodes = saved.nodes.map(normalizeNode);
    } else if (saved.source || saved.processors || saved.sink) {
      // 旧结构迁移：source → 链首，processors → 中间，sink → 链尾
      const nodes = [];
      if (saved.source) nodes.push(normalizeNode(saved.source));
      for (const p of Array.isArray(saved.processors) ? saved.processors : []) {
        nodes.push(normalizeNode(p));
      }
      if (saved.sink) nodes.push(normalizeNode(saved.sink));
      if (nodes.length) cfg.nodes = nodes;
    }

    // 确保首尾不变量：链首必须是 source，链尾必须是 sink
    const nodes = cfg.nodes;
    // 检查链首
    if (nodes.length === 0 || roleOf(nodes[0].kind) !== "source") {
      // 需要在链首插入默认 source
      const def = defaultConfig().nodes.find((n) => roleOf(n.kind) === "source");
      if (def) nodes.unshift({ ...def, options: { ...def.options } });
    }
    // 检查链尾
    if (nodes.length === 0 || roleOf(nodes[nodes.length - 1].kind) !== "sink") {
      // 需要在链尾追加默认 sink
      const def = defaultConfig().nodes.find((n) => roleOf(n.kind) === "sink");
      if (def) nodes.push({ ...def, options: { ...def.options } });
    }

    state.config = cfg;
  } catch {}
}

// ── 轮询 ────────────────────────────────────────────────────

function startStatsPolling() {
  if (statsTimer) return;
  statsTimer = setInterval(async () => {
    try {
      const s = await invoke("dn_get_state");
      stats.framesProcessed = s.framesProcessed ?? 0;
      stats.drops = s.drops ?? 0;
      stats.latencyMs = Number.isFinite(s.latencyMs) ? s.latencyMs : 0;
      stats.inputDb = Number.isFinite(s.inputDb) ? s.inputDb : -60;
      stats.outputDb = Number.isFinite(s.outputDb) ? s.outputDb : -60;
      stats.nrDb = Number.isFinite(s.nrDb) ? s.nrDb : 0;
      stats.processorCount = s.processorCount ?? 0;
      state.running = !!s.running;
    } catch {}
  }, 200);
}

function stopStatsPolling() {
  if (statsTimer) {
    clearInterval(statsTimer);
    statsTimer = 0;
  }
}

/** 60ms 拉一次频谱 */
export function startSpectrumPolling(onBars) {
  if (spectrumTimer) return;
  const tick = async () => {
    try {
      const bars = await invoke("dn_get_spectrum");
      if (Array.isArray(bars)) onBars(bars);
    } catch {}
  };
  tick();
  spectrumTimer = setInterval(tick, 60);
}

export function stopSpectrumPolling() {
  if (spectrumTimer) {
    clearInterval(spectrumTimer);
    spectrumTimer = 0;
  }
}

/**
 * 80ms 拉一次各音平表实例的电平。
 * 回调参数：{ "<插件实例 id>": dB, ... }；旧内核没有 pl_get_meter_levels 时，
 * 回退成 pl_get_levels 并把值放在 __all 上。
 */
export function startMeterPolling(onLevels) {
  if (meterTimer) return;
  let fallback = false;
  const tick = async () => {
    if (!fallback) {
      try {
        const levels = await invoke("pl_get_meter_levels");
        if (levels && typeof levels === "object") {
          onLevels(levels);
          return;
        }
      } catch {
        fallback = true;
      }
    }
    try {
      const [inputDb] = await invoke("pl_get_levels");
      onLevels({ __all: Number(inputDb) });
    } catch {}
  };
  tick();
  meterTimer = setInterval(tick, 80);
}

export function stopMeterPolling() {
  if (meterTimer) {
    clearInterval(meterTimer);
    meterTimer = 0;
  }
}

// ── 主 composable ───────────────────────────────────────────

export function useAudioPipeline() {
  /** 拉取后端实际生效的降噪模型（含回退信息） */
  async function refreshDenoiseStatus() {
    try {
      const s = await invoke("dn_denoise_status");
      if (s) {
        state.denoiseStatus = {
          requested: s.requested || "",
          actual: s.actual || "",
          fallback: !!s.fallback,
        };
      }
    } catch {}
  }

  /** 把当前配置推给后端并按需重启 */
  async function apply(rebuild = true) {
    persist();
    const cfg = cloneConfig(state.config);
    try {
      if (rebuild) {
        await invoke("pl_apply_config", { config: cfg });
      } else {
        await invoke("pl_apply_config", { config: cfg });
      }
    } catch (e) {
      console.error("[pipeline] 应用配置失败", e);
    }
    await refreshDenoiseStatus();
  }

  return {
    state: readonly(state),
    stats: readonly(stats),
    refreshDenoiseStatus,

    /** 判断某个索引的节点是否被锁定（链首 source 或链尾 sink） */
    isLockedNode,

    /** 初始化：读偏好 + 拉插件表 + 枚举设备；autostart:false 用于设置窗等辅助窗口，避免重启主窗口已在运行的管道 */
    async init({ autostart = true } = {}) {
      restore();
      try {
        state.plugins = (await invoke("pl_get_plugins")) || [];
      } catch (e) {
        console.warn("[pipeline] 获取插件列表失败", e);
      }
      try {
        state.deepfilterAvailable = !!(await invoke("dn_deepfilter_available"));
      } catch {
        state.deepfilterAvailable = false;
      }
      await this.refreshDevices();
      if (state.config.audioProcessingOn) {
        if (autostart) {
          try {
            await invoke("pl_start", { config: cloneConfig(state.config) });
            state.running = true;
            startStatsPolling();
          } catch (e) {
            console.warn("[pipeline] 启动失败", e);
            state.config.audioProcessingOn = false;
            persist();
          }
        } else {
          // 只同步运行状态用于展示，不重复 pl_start
          try {
            const s = await invoke("dn_get_state");
            state.running = !!s?.running;
          } catch {}
          // 偏好里是开着、后端却没跑 → 关掉开关，避免「已开启但频谱不动」
          if (state.config.audioProcessingOn && !state.running) {
            state.config.audioProcessingOn = false;
            persist();
          }
          if (state.running) startStatsPolling();
        }
      }
      await refreshDenoiseStatus();
    },

    async refreshDevices() {
      try {
        const [captures, renders] = await invoke("dn_get_devices");
        state.inputDevices = captures || [];
        state.outputDevices = renders || [];
        // 给没选设备的输入/输出节点补一个默认设备
        for (const node of state.config.nodes) {
          const role = roleOf(node.kind);
          if (role === "source" && !node.options?.device_id) {
            const d = state.inputDevices.find((x) => x.isDefault) || state.inputDevices[0];
            if (d) node.options = { ...(node.options || {}), device_id: d.id };
          }
          if (role === "sink" && !node.options?.device_id) {
            const d = state.outputDevices.find((x) => x.isDefault) || state.outputDevices[0];
            if (d) node.options = { ...(node.options || {}), device_id: d.id };
          }
        }
      } catch (e) {
        console.warn("[pipeline] 枚举设备失败", e);
      }
    },

    // ── 总开关 ──────────────────────────────────────────
    async setAudioProcessing(on) {
      state.config.audioProcessingOn = !!on;
      persist();
      if (on) {
        try {
          await invoke("pl_start", { config: cloneConfig(state.config) });
          state.running = true;
          playStartSound();
          startStatsPolling();
          await refreshDenoiseStatus();
        } catch (e) {
          console.error("[pipeline] 启动失败", e);
          state.config.audioProcessingOn = false;
          persist();
          state.running = false;
        }
      } else {
        try {
          await invoke("pl_stop");
        } catch (e) {
          console.warn("[pipeline] 停止失败", e);
        }
        state.running = false;
        stopStatsPolling();
        playStopSound();
      }
    },

    // ── 节点链操作（输入设备 / 插件 / 输出设备统一为一个有序列表）──
    /** 新增节点一律插入到最后一个 sink 之前（保证链尾 sink 固定不动） */
    async addPlugin(kind) {
      const desc = state.plugins.find((p) => p.kind === kind);
      if (!desc) return;
      if (
        desc.multiInstance === false &&
        state.config.nodes.some((n) => n.kind === kind)
      ) {
        return;
      }
      const role = roleOf(kind);
      // 主输出仍用 sink-0 命名；监听等其它 sink 用 kind 前缀
      const base =
        kind === "input_device"
          ? "source"
          : kind === "output_device"
            ? "sink"
            : kind;
      const node = {
        kind,
        id: uniqueId(base, state.config.nodes),
        enabled: true,
        params: defaultParams(kind),
        options: {},
      };
      if (role === "source") {
        node.options.device_id =
          state.inputDevices.find((d) => d.isDefault)?.id ||
          state.inputDevices[0]?.id ||
          "";
      }
      if (role === "sink") {
        // 监听默认选「非主输出」设备，避免与 VB-Cable 同设备导致听不到 / 冲突
        const mainOut = state.config.nodes.find((n) => n.kind === "output_device")
          ?.options?.device_id;
        const outs = state.outputDevices || [];
        const pick =
          kind === "monitor"
            ? outs.find((d) => d.id && d.id !== mainOut && !/cable/i.test(d.name || "")) ||
              outs.find((d) => d.id && d.id !== mainOut) ||
              outs.find((d) => d.isDefault) ||
              outs[0]
            : outs.find((d) => d.isDefault) || outs[0];
        node.options.device_id = pick?.id || "";
      }
      // 插入到最后一个 sink 之前（保持链尾 sink 锁定）
      const pos = insertPosition();
      state.config.nodes.splice(pos, 0, node);
      await apply();
    },

    /** 移除节点（链首 source 和链尾 sink 被锁定，不可删除） */
    async removePlugin(id) {
      const i = state.config.nodes.findIndex((n) => n.id === id);
      if (i < 0) return;
      // 锁定节点不可删除
      if (isLockedNode(i)) return;
      const removed = state.config.nodes[i];
      if (roleOf(removed.kind) === "source" && state.config.audioProcessingOn) {
        // 移除采集源必须停链，否则后端会因为没有输入设备而启动失败
        try {
          await invoke("pl_stop");
        } catch {}
        state.config.audioProcessingOn = false;
        state.running = false;
        stopStatsPolling();
      }
      state.config.nodes.splice(i, 1);
      await apply();
    },

    /** 上移 / 下移（锁定节点不可移动） */
    async movePlugin(id, delta) {
      const i = state.config.nodes.findIndex((n) => n.id === id);
      const j = i + delta;
      if (i < 0 || j < 0 || j >= state.config.nodes.length) return;
      // 锁定节点不可移动
      if (isLockedNode(i)) return;
      // 不能把非锁定节点移到锁定位置（比如上移到链首 source 位置，或下移到链尾 sink 位置）
      if (isLockedNode(j)) return;
      const arr = state.config.nodes;
      [arr[i], arr[j]] = [arr[j], arr[i]];
      await apply();
    },

    /** 拖拽排序：把 from 位置的节点移动到 to 位置（锁定节点不可移动，且不能越过锁定边界） */
    async reorderNodes(from, to) {
      const arr = state.config.nodes;
      if (
        from === to ||
        from < 0 ||
        to < 0 ||
        from >= arr.length ||
        to >= arr.length
      ) {
        return;
      }
      // 锁定节点不能作为拖拽源
      if (isLockedNode(from)) return;
      // 不能把节点拖到锁定位置（链首 source 或链尾 sink 的位置）
      if (isLockedNode(to)) return;
      // 也不能让节点越过锁定边界：from 和 to 之间不能包含锁定节点
      // 比如用户把第2个 processor 拖到末尾（sink位置），这已经被上面的 to 检查拦住了
      // 但如果 from=2, to=0 也被拦住了（isLockedNode(0)），没问题
      const [moved] = arr.splice(from, 1);
      arr.splice(to, 0, moved);
      await apply();
    },

    /** 启用/禁用节点（禁用 = 跳过，仍占位保持顺序） */
    async togglePlugin(id) {
      const n = state.config.nodes.find((x) => x.id === id);
      if (!n) return;
      n.enabled = !n.enabled;
      await apply();
    },

    /** 修改插件参数 */
    async setPluginParam(id, key, value) {
      const n = state.config.nodes.find((x) => x.id === id);
      if (!n) return;
      n.params[key] = value;
      await apply();
    },

    /** 设置节点字符串选项（设备 ID 等） */
    async setNodeOption(id, key, value) {
      const n = state.config.nodes.find((x) => x.id === id);
      if (!n) return;
      n.options = { ...(n.options || {}), [key]: value ?? "" };
      await apply();
    },

    /** 重置为默认流水线（保留当前输入/输出设备选择） */
    async resetChain() {
      const processingOn = !!state.config.audioProcessingOn;
      const sourceNode = state.config.nodes.find((n) => n.kind === "input_device");
      const sinkNode = state.config.nodes.find((n) => n.kind === "output_device");
      const devIn = sourceNode?.options?.device_id || "";
      const devOut = sinkNode?.options?.device_id || "";
      const next = defaultConfig();
      next.audioProcessingOn = processingOn;
      for (const n of next.nodes) {
        if (n.kind === "input_device") {
          n.options.device_id =
            devIn ||
            state.inputDevices.find((d) => d.isDefault)?.id ||
            state.inputDevices[0]?.id ||
            "";
        }
        if (n.kind === "output_device") {
          n.options.device_id =
            devOut ||
            state.outputDevices.find((d) => d.isDefault)?.id ||
            state.outputDevices[0]?.id ||
            "";
        }
        // 有插件表时用注册表默认参数覆盖硬编码值
        const params = defaultParams(n.kind);
        if (Object.keys(params).length) n.params = params;
      }
      state.config = next;
      await apply();
    },
  };
}
