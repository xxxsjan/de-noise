<template>
  <div class="flex min-h-0 flex-1 gap-3">
    <!-- 左侧：添加节点（纵向菜单） -->
    <aside
      class="flex w-[132px] shrink-0 flex-col overflow-hidden rounded-[14px]"
      style="background: rgba(44, 44, 46, 0.88)"
    >
      <div
        class="flex shrink-0 items-center justify-between gap-1 border-b border-white/[0.06] px-2.5 py-2"
      >
        <span class="text-[12px] font-medium text-[#8e8e93]">添加节点</span>
        <button
          type="button"
          class="cursor-pointer rounded-full border-0 px-2 py-0.5 text-[11px] font-medium text-[#ffd60a] transition-opacity hover:opacity-80"
          style="background: rgba(255, 159, 10, 0.16)"
          title="重置流水线为默认顺序"
          @click="pipeline.resetChain()"
        >
          重置
        </button>
      </div>
      <div class="flex min-h-0 flex-1 flex-col gap-1.5 overflow-y-auto p-2">
        <button
          v-for="d in allPlugins"
          :key="d.kind"
          type="button"
          class="w-full cursor-pointer rounded-[10px] border-0 px-2 py-2 text-left text-[12px] leading-snug text-[#ebebf5]/90 transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-40"
          style="background: rgba(118, 118, 128, 0.24)"
          :title="canAddPlugin(d) ? d.description : '该插件只能添加一个'"
          :disabled="!canAddPlugin(d)"
          @click="pipeline.addPlugin(d.kind)"
        >
          + {{ d.name }}
        </button>
      </div>
    </aside>

    <!-- 右侧：流水线 -->
    <section
      class="min-h-0 min-w-0 flex-1 overflow-y-auto rounded-[14px] p-3.5"
      style="background: rgba(44, 44, 46, 0.88)"
    >
      <!-- 节点（从 ☰ 拖拽；空隙白线标示松手插入位置） -->
      <template v-for="(node, idx) in state.config.nodes" :key="node.id">
        <div
          :data-node-idx="idx"
          class="relative mb-2.5 rounded-[12px] px-2.5 py-2"
          style="background: rgba(118, 118, 128, 0.12)"
          :class="{
            'opacity-50': !node.enabled && dragFrom !== idx,
            'opacity-40 ring-1 ring-[#0a84ff]/45': dragFrom === idx,
          }"
        >
          <!-- 叠在卡片上方空隙，不撑开布局 -->
          <div
            v-if="showDropGap(idx)"
            class="pointer-events-none absolute inset-x-0 top-0 z-10 flex -translate-y-1/2 items-center"
            aria-hidden="true"
          >
            <div class="h-[2px] w-full rounded-full bg-white/90 shadow-[0_0_8px_rgba(255,255,255,0.5)]" />
            <span
              class="absolute left-1/2 -translate-x-1/2 whitespace-nowrap rounded bg-black/80 px-1.5 py-0.5 text-[10px] text-white"
            >
              松手插入到此空隙
            </span>
          </div>
        <div class="flex items-center gap-2">
          <!-- 拖拽手柄（锁定节点不可拖拽） -->
          <span
            class="shrink-0 select-none touch-none text-gray-600"
            :class="isLocked(idx) ? 'cursor-not-allowed opacity-40' : 'cursor-grab active:cursor-grabbing'"
            :title="isLocked(idx) ? '锁定节点不可拖动' : '拖拽排序'"
            @pointerdown="onDragHandleDown($event, idx)"
          >☰</span>

          <!-- 勾选启用 -->
          <input
            type="checkbox"
            class="h-3.5 w-3.5 shrink-0 cursor-pointer accent-[#0a84ff]"
            :checked="node.enabled"
            @change="pipeline.togglePlugin(node.id)"
          />

          <!-- 序号 + 名称 -->
          <span
            class="inline-flex h-4 min-w-4 shrink-0 items-center justify-center rounded-full px-1 text-[10px] font-semibold text-[#ebebf5]/90"
            style="background: rgba(118, 118, 128, 0.28)"
          >
            {{ idx + 1 }}
          </span>
          <span class="min-w-0 flex-1 truncate text-[13px] text-[#f5f5f7]">
            {{ pluginName(node.kind) }}
          </span>

          <!-- 锁定图标（链首输入 / 链尾输出） -->
          <span
            v-if="isLocked(idx)"
            class="shrink-0 text-[10px] text-gray-500"
            :title="idx === 0 ? '输入设备（锁定）' : '输出设备（锁定）'"
          >🔒</span>

          <!-- 排序按钮 -->
          <button
            type="button"
            class="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded border-0 bg-transparent text-gray-500 hover:bg-white/5 hover:text-gray-200 disabled:cursor-not-allowed disabled:opacity-30 disabled:hover:bg-transparent disabled:hover:text-gray-500"
            :disabled="isLocked(idx) || isLocked(idx - 1)"
            title="上移"
            @click="pipeline.movePlugin(node.id, -1)"
          >
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="h-3 w-3" aria-hidden="true"><path d="M12 19V5M5 12l7-7 7 7" /></svg>
          </button>
          <button
            type="button"
            class="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded border-0 bg-transparent text-gray-500 hover:bg-white/5 hover:text-gray-200 disabled:cursor-not-allowed disabled:opacity-30 disabled:hover:bg-transparent disabled:hover:text-gray-500"
            :disabled="isLocked(idx) || isLocked(idx + 1)"
            title="下移"
            @click="pipeline.movePlugin(node.id, 1)"
          >
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="h-3 w-3" aria-hidden="true"><path d="M12 5v14M19 12l-7 7-7-7" /></svg>
          </button>

          <!-- 删除（锁定节点不可删除） -->
          <button
            v-if="!isLocked(idx)"
            type="button"
            class="inline-flex h-5 w-5 shrink-0 cursor-pointer items-center justify-center rounded border-0 bg-transparent text-gray-500 hover:bg-red-500/15 hover:text-red-300"
            title="移除节点"
            @click="pipeline.removePlugin(node.id)"
          >
            <svg xmlns="http://www.w3.org/2000/svg" viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="2" class="h-3 w-3" aria-hidden="true"><path d="M3 6h18M8 6V4h8v2M19 6l-1 14H6L5 6" /></svg>
          </button>
        </div>

        <!-- 输入设备：选择设备（自定义列表，避免透明窗原生 select 裁切） -->
        <div
          v-if="roleOf(node.kind) === 'source'"
          class="mt-2 flex items-start gap-2 pl-6"
        >
          <span class="mt-1.5 w-20 shrink-0 text-[11px] text-[#8e8e93]">设备</span>
          <DevicePicker
            class="min-w-0 flex-1"
            :devices="state.inputDevices"
            :model-value="node.options?.device_id || ''"
            @update:model-value="onNodeDevice(node, $event)"
            @open="pipeline.refreshDevices()"
          />
        </div>

        <!-- 输出 / 监听：选择渲染设备 -->
        <div
          v-else-if="roleOf(node.kind) === 'sink'"
          class="mt-2 flex items-start gap-2 pl-6"
        >
          <span class="mt-1.5 w-20 shrink-0 text-[11px] text-[#8e8e93]">
            {{ node.kind === "monitor" ? "监听设备" : "设备" }}
          </span>
          <DevicePicker
            class="min-w-0 flex-1"
            :devices="state.outputDevices"
            :model-value="node.options?.device_id || ''"
            @update:model-value="onNodeDevice(node, $event)"
            @open="pipeline.refreshDevices()"
          />
        </div>

        <!-- 频谱图（仅频谱插件） -->
        <div v-if="node.kind === 'spectrum'" class="relative mt-2 pl-6">
          <canvas
            :ref="(el) => setSpectrumCanvas(el)"
            width="320"
            height="60"
            class="w-full rounded-[10px] border-0"
            style="background: rgba(0, 0, 0, 0.35)"
          ></canvas>
          <div
            v-if="!state.running || !node.enabled"
            class="pointer-events-none absolute inset-0 left-6 flex items-center justify-center rounded bg-black/50 text-[11px] text-gray-400"
          >
            {{ !node.enabled ? "节点已关闭" : "开启「音频处理」后显示" }}
          </div>
        </div>

        <!-- 音平表（仅音平表插件，按实例 id 取该位置的电平） -->
        <div v-if="node.kind === 'level_meter'" class="relative mt-2 pl-6">
          <canvas
            :ref="(el) => setMeterCanvas(node.id, el)"
            width="360"
            height="20"
            class="w-full rounded-[10px] border-0"
            style="background: rgba(0, 0, 0, 0.4)"
          ></canvas>
          <div
            v-if="!state.running || !node.enabled"
            class="pointer-events-none absolute inset-0 left-6 flex items-center justify-center rounded bg-black/50 text-[11px] text-gray-400"
          >
            {{ !node.enabled ? "节点已关闭" : "开启「音频处理」后显示" }}
          </div>
        </div>

        <!-- 插件参数 -->
        <div
          v-if="node.enabled && roleOf(node.kind) === 'processor' && paramSpecs(node.kind).length"
          class="mt-2 flex flex-col gap-2 pl-6"
        >
          <div
            v-for="spec in paramSpecs(node.kind)"
            :key="spec.key"
            class="flex items-center gap-2"
          >
            <span class="flex w-20 shrink-0 items-center gap-1 text-[11px] text-[#8e8e93]">
              <span class="truncate">{{ spec.label }}</span>
              <span
                v-if="helpFor(node.kind, spec.key)"
                class="group relative inline-flex h-3.5 w-3.5 shrink-0 cursor-help items-center justify-center rounded-full bg-white/15 text-[9px] font-bold text-[#c7c7cc]"
              >
                ?
                <span
                  class="pointer-events-none absolute left-0 top-5 z-40 hidden w-60 rounded-lg p-2 text-left text-[11px] font-normal leading-relaxed text-[#e5e7eb] shadow-xl group-hover:block"
                  style="background: rgba(20, 20, 22, 0.98); border: 1px solid rgba(255, 255, 255, 0.12)"
                >
                  {{ helpFor(node.kind, spec.key) }}
                </span>
              </span>
            </span>

            <!-- 枚举 -->
            <select
              v-if="spec.isChoice"
              :value="node.params[spec.key]"
              class="min-w-0 flex-1 cursor-pointer rounded-[8px] border-0 px-1.5 py-1 text-[11px] text-[#f5f5f7] outline-none focus:ring-2 focus:ring-[#0a84ff]/35"
              style="background: rgba(118, 118, 128, 0.24)"
              @change="pipeline.setPluginParam(node.id, spec.key, Number($event.target.value))"
            >
              <option
                v-for="(c, ci) in spec.choices"
                :key="c"
                :value="ci"
              >
                {{ c }}
              </option>
            </select>

            <!-- 滑块 -->
            <template v-else>
              <input
                type="range"
                :min="spec.min"
                :max="spec.max"
                :step="spec.step"
                :value="node.params[spec.key] ?? spec.default"
                class="min-w-0 flex-1 cursor-pointer accent-[#0a84ff]"
                @input="pipeline.setPluginParam(node.id, spec.key, Number($event.target.value))"
              />
              <span class="w-12 shrink-0 text-right text-[11px] tabular-nums text-[#98989d]">
                {{ formatParamValue(node.params[spec.key] ?? spec.default, spec) }}
              </span>
            </template>
          </div>
        </div>
        </div>
      </template>

      <!-- 链尾空隙：仅当最后一个节点不是 sink 时才显示（否则锁定边界不可越） -->
      <div
        v-if="!lastNodeIsSink() && showDropGap(state.config.nodes.length)"
        class="relative z-10 mb-1 flex h-3 items-center"
        aria-hidden="true"
      >
        <div class="h-[2px] w-full rounded-full bg-white/90 shadow-[0_0_8px_rgba(255,255,255,0.5)]" />
        <span
          class="pointer-events-none absolute left-1/2 -translate-x-1/2 whitespace-nowrap rounded bg-black/80 px-1.5 py-0.5 text-[10px] text-white"
        >
          松手插入到此空隙
        </span>
      </div>

      <p v-if="!state.config.nodes.length" class="m-0 py-6 text-center text-[12px] text-[#8e8e93]">
        链是空的，点左侧按钮添加节点（输入设备 / 插件 / 输出设备）
      </p>
    </section>
  </div>
</template>

<script setup>
import { computed, onMounted, onUnmounted, ref } from "vue";
import {
  useAudioPipeline,
  startSpectrumPolling,
  stopSpectrumPolling,
  startMeterPolling,
  stopMeterPolling,
} from "../composables/audio/useAudioPipeline.js";
import DevicePicker from "./DevicePicker.vue";

const pipeline = useAudioPipeline();
const state = pipeline.state;

/** 节点角色（source / sink / processor） */
function roleOf(kind) {
  const d = (state.plugins || []).find((p) => p.kind === kind);
  if (d?.role) return d.role;
  if (kind === "input_device") return "source";
  if (kind === "output_device" || kind === "monitor") return "sink";
  return "processor";
}

/** 判断某个索引的节点是否被锁定（链首 source 或链尾 sink 不可删除/移动） */
function isLocked(idx) {
  return pipeline.isLockedNode(idx);
}

/** 链尾是否是 sink */
function lastNodeIsSink() {
  const nodes = state.config.nodes;
  return nodes.length > 0 && roleOf(nodes[nodes.length - 1].kind) === "sink";
}

/** 画布句柄放非响应式 Map：ref 回调里写 reactive 会在生产环境触发无限重渲染，窗体卡死 */
let spectrumCanvasEl = null;
/** @type {Map<string, HTMLCanvasElement>} */
const meterCanvasById = new Map();

function setSpectrumCanvas(el) {
  spectrumCanvasEl = el || null;
}

function setMeterCanvas(id, el) {
  if (!id) return;
  if (el) meterCanvasById.set(id, el);
  else meterCanvasById.delete(id);
}

// ── 音平表 / 频谱：分段色彩（绿 → 橙 → 红）──
const METER_MIN_DB = -60;
const METER_MAX_DB = 0;
const METER_SEGMENTS = 40;
/** 段索引分界：绿 [0, GREEN) / 橙 [GREEN, ORANGE) / 红 [ORANGE, N) */
const METER_GREEN_END = 28;
const METER_ORANGE_END = 35;
const METER_COLORS = {
  green: { on: "#22c55e", off: "#14532d66" },
  orange: { on: "#f59e0b", off: "#78350f66" },
  red: { on: "#ef4444", off: "#7f1d1d66" },
};
/** 频谱渐变缓存（对齐 MeowMic：底绿 → 60% 橙 → 顶红） */
let spectrumGradient = null;
let spectrumGradientH = 0;

function ensureSpectrumGradient(ctx, height) {
  if (spectrumGradient && spectrumGradientH === height) return spectrumGradient;
  spectrumGradientH = height;
  spectrumGradient = ctx.createLinearGradient(0, height, 0, 0);
  spectrumGradient.addColorStop(0, "#10b981");
  spectrumGradient.addColorStop(0.6, "#f59e0b");
  spectrumGradient.addColorStop(1, "#ef4444");
  return spectrumGradient;
}

function drawSpectrum(bars) {
  const canvas = spectrumCanvasEl;
  if (!canvas) return;
  const ctx = canvas.getContext("2d");
  if (!ctx) return;
  const w = canvas.width;
  const h = canvas.height;
  ctx.clearRect(0, 0, w, h);
  const grad = ensureSpectrumGradient(ctx, h);
  const n = bars.length || 48;
  const barW = w / n;
  for (let i = 0; i < n; i++) {
    const v = Math.max(0, Math.min(1, bars[i] || 0));
    const bh = v * h;
    if (bh < 0.5) continue;
    ctx.fillStyle = grad;
    ctx.fillRect(i * barW + 1, h - bh, Math.max(1, barW - 2), bh);
  }
}
/** 峰值保持（按实例 id） */
const meterPeakById = {};

function meterZone(i) {
  if (i < METER_GREEN_END) return "green";
  if (i < METER_ORANGE_END) return "orange";
  return "red";
}

function drawMeter(levels) {
  const meters = (state.config.nodes || []).filter((n) => n.kind === "level_meter");
  for (const meter of meters) {
    const canvas = meterCanvasById.get(meter.id);
    if (!canvas) continue;
    const ctx = canvas.getContext("2d");
    if (!ctx) continue;

    const w = canvas.width;
    const h = canvas.height;
    const raw = levels?.[meter.id] ?? levels?.__all ?? METER_MIN_DB;
    const db = Math.min(METER_MAX_DB, Math.max(METER_MIN_DB, Number(raw) || METER_MIN_DB));
    const ratio = (db - METER_MIN_DB) / (METER_MAX_DB - METER_MIN_DB);
    const lit = Math.round(ratio * METER_SEGMENTS);

    // 峰值保持：慢回落
    const prev = meterPeakById[meter.id] ?? 0;
    const peak = lit >= prev ? lit : Math.max(0, prev - 0.35);
    meterPeakById[meter.id] = peak;
    const peakIdx = Math.min(METER_SEGMENTS - 1, Math.floor(peak));

    ctx.clearRect(0, 0, w, h);
    ctx.fillStyle = "rgba(0,0,0,0.35)";
    ctx.fillRect(0, 0, w, h);

    const gap = 2;
    const padX = 4;
    const padY = 5;
    const segW = (w - padX * 2 - gap * (METER_SEGMENTS - 1)) / METER_SEGMENTS;
    const segH = h - padY * 2;

    for (let i = 0; i < METER_SEGMENTS; i++) {
      const zone = meterZone(i);
      const on = i < lit;
      ctx.fillStyle = on ? METER_COLORS[zone].on : METER_COLORS[zone].off;
      const x = padX + i * (segW + gap);
      ctx.fillRect(x, padY, Math.max(1, segW), segH);
    }

    // 峰值指示：当前峰值所在段上方一小条（参考图右上红点）
    if (peak > 0.5) {
      const zone = meterZone(peakIdx);
      const x = padX + peakIdx * (segW + gap);
      ctx.fillStyle = METER_COLORS[zone].on;
      ctx.fillRect(x, 1, Math.max(1, segW), 3);
    }

    const label = `${db <= METER_MIN_DB ? "-60.0" : db.toFixed(1)} dB`;
    ctx.font = "10px ui-monospace, SFMono-Regular, Menlo, monospace";
    ctx.textBaseline = "middle";
    ctx.textAlign = "right";
    const tw = ctx.measureText(label).width;
    ctx.fillStyle = "rgba(0,0,0,0.55)";
    ctx.fillRect(w - tw - 12, (h - 14) / 2, tw + 8, 14);
    ctx.fillStyle = "#e5e7eb";
    ctx.fillText(label, w - 8, h / 2);
  }
}

onMounted(() => {
  startSpectrumPolling(drawSpectrum);
  startMeterPolling(drawMeter);
});

onUnmounted(() => {
  stopSpectrumPolling();
  stopMeterPolling();
});

/** 可添加的插件（全部角色：输入设备 / 处理插件 / 输出设备） */
const allPlugins = computed(() => state.plugins || []);

/** 单实例插件已在链上则不可再加 */
function canAddPlugin(d) {
  if (!d) return false;
  if (d.multiInstance !== false) return true;
  return !(state.config.nodes || []).some((n) => n.kind === d.kind);
}

/** 按类型 ID 查显示名 */
function pluginName(kind) {
  const d = (state.plugins || []).find((p) => p.kind === kind);
  return d?.name || kind;
}

/** 按类型 ID 查参数规格 */
function paramSpecs(kind) {
  const d = (state.plugins || []).find((p) => p.kind === kind);
  return d?.params || [];
}

/** 参数说明（悬停问号提示）；键为 `kind:key` */
const PARAM_HELP = {
  "agc:target_db":
    "目标电平：人声段自动拉到这个响度。设得越高增益越大，底噪也越容易被一起抬起来。",
  "agc:speed":
    "跟随速度：0.01–1，越大增益追随人声越快，也更容易听出音量起伏；默认 0.15（等于旧的 0.15/0.05/0.3 三档速率）。运行中拖动立即生效，不会断音。",
  "noise_gate:open_threshold":
    "打开阈值：瞬时幅值高于它，门立刻打开。一般设在噪声底之上 6–10 dB，太低会被咳嗽/键盘误开。",
  "noise_gate:close_threshold":
    "关闭阈值：峰值包络低于它，门才关。要比打开阈值低 4–8 dB 形成滞回，避免门在阈值附近反复开关。",
  "noise_gate:attack_time":
    "启动时间：从静音到完全放行的斜坡时长。太大（>50ms）会吞字头，太小（<5ms）可能听到“啪”声。",
  "noise_gate:hold_time":
    "保持时间：包络跌破关闭阈值后，仍保持全开的时长；防止一句话中间的换气/停顿把一个字切断。",
  "noise_gate:release_time":
    "释放时间：关门后增益降到 0 的斜坡时长。太小会产生“呼吸感”，太大则安静段噪声收不干净。",
};
function helpFor(kind, key) {
  return PARAM_HELP[`${kind}:${key}`] || "";
}

/** 参数旁显示值：% 类按倍率×100，其余原样 + 单位 */
function formatParamValue(raw, spec) {
  const v = Number(raw);
  const n = Number.isFinite(v) ? v : Number(spec?.default) || 0;
  const unit = spec?.unit || "";
  if (unit === "%") return `${Math.round(n * 100)}%`;
  if (unit === "dB") return `${n.toFixed(0)} dB`;
  return unit ? `${n}${unit}` : String(n);
}

// ── 拖拽排序（指针事件；dropInsertAt = 空隙下标，插到该下标之前）──
const dragFrom = ref(-1);
/** 松手后插入到第几个空隙：0=最前，nodes.length=最后 */
const dropInsertAt = ref(-1);

/** 获取可拖拽的空隙范围：[minGap, maxGap] */
function allowedGapRange() {
  const nodes = state.config.nodes;
  let minGap = 0; // 链首之前的空隙
  let maxGap = nodes.length; // 链尾之后的空隙
  // 如果链首是 source，不能拖到它前面（gap 0 被禁止）
  if (nodes.length > 0 && roleOf(nodes[0].kind) === "source") {
    minGap = 1; // 只能插到 source 及其之后的空隙
  }
  // 如果链尾是 sink，不能拖到它后面
  if (nodes.length > 0 && roleOf(nodes[nodes.length - 1].kind) === "sink") {
    maxGap = nodes.length - 1; // 最后一个空隙是 sink 之前的那个
  }
  return [minGap, maxGap];
}

function isNoOpDrop(from, insertAt) {
  // 插到自身前后空隙等于没动
  return insertAt === from || insertAt === from + 1;
}

/** 空隙是否在允许范围内（不越过锁定边界） */
function isAllowedGap(gapIdx) {
  const [minGap, maxGap] = allowedGapRange();
  return gapIdx >= minGap && gapIdx <= maxGap;
}

function showDropGap(gapIdx) {
  if (dragFrom.value < 0 || dropInsertAt.value < 0) return false;
  if (dropInsertAt.value !== gapIdx) return false;
  if (!isAllowedGap(gapIdx)) return false;
  return !isNoOpDrop(dragFrom.value, dropInsertAt.value);
}

/** 按指针 Y 判断落在哪条空隙（卡片上半=其前，下半=其后） */
function resolveDropInsertAt(clientY) {
  const cards = document.querySelectorAll("[data-node-idx]");
  if (!cards.length) {
    return isAllowedGap(0) ? 0 : -1;
  }
  const [minGap, maxGap] = allowedGapRange();
  for (const card of cards) {
    const rect = card.getBoundingClientRect();
    const idx = Number(card.getAttribute("data-node-idx"));
    if (!Number.isFinite(idx)) continue;
    const mid = rect.top + rect.height / 2;
    if (clientY < mid) {
      if (idx <= maxGap) return Math.max(minGap, idx);
    }
  }
  // 没找到 → 尝试插到最后
  const result = Math.min(maxGap, cards.length);
  return Math.max(minGap, result);
}

function onDragHandleDown(e, idx) {
  if (e.button !== 0) return;
  // 锁定节点不可拖拽
  if (isLocked(idx)) return;
  e.preventDefault();
  e.stopPropagation();
  dragFrom.value = idx;
  // 初始空隙定位在节点自身位置（移动后才更新）
  const [minGap, maxGap] = allowedGapRange();
  dropInsertAt.value = Math.max(minGap, Math.min(maxGap, idx));
  try {
    e.currentTarget.setPointerCapture?.(e.pointerId);
  } catch {}

  const onMove = (ev) => {
    const resolved = resolveDropInsertAt(ev.clientY);
    if (resolved >= 0) dropInsertAt.value = resolved;
  };

  const onUp = () => {
    window.removeEventListener("pointermove", onMove);
    window.removeEventListener("pointerup", onUp);
    window.removeEventListener("pointercancel", onUp);
    const from = dragFrom.value;
    let insertAt = dropInsertAt.value;
    dragFrom.value = -1;
    dropInsertAt.value = -1;
    if (from < 0 || insertAt < 0 || isNoOpDrop(from, insertAt)) return;
    // 再检查一次插入位置是否合法（不越过锁定边界）
    if (!isAllowedGap(insertAt)) return;
    // 先删后插：insertAt 是删除前的空隙下标
    let dest = insertAt;
    if (insertAt > from) dest = insertAt - 1;
    pipeline.reorderNodes(from, dest);
  };

  window.addEventListener("pointermove", onMove);
  window.addEventListener("pointerup", onUp);
  window.addEventListener("pointercancel", onUp);
}

/** 切换某个节点的设备（输入/输出节点用）；不允许清空 */
function onNodeDevice(node, deviceId) {
  if (!deviceId) return;
  pipeline.setNodeOption(node.id, "device_id", deviceId);
}

async function refreshDevices() {
  await pipeline.refreshDevices();
}
</script>
