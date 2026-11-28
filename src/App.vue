<script setup>
import { computed, onMounted, onUnmounted, ref } from "vue";
import { invoke } from "@tauri-apps/api/core";
import { listen } from "@tauri-apps/api/event";
import { useAudioPipeline } from "./composables/audio/useAudioPipeline.js";
import PipelineEditor from "./components/PipelineEditor.vue";

const pipeline = useAudioPipeline();
const state = pipeline.state;
const stats = pipeline.stats;

/** VB-Cable 虚拟声卡是否已安装（null=检测中/未知） */
const vbCableInstalled = ref(null);

function roleOf(kind) {
  const d = (state.plugins || []).find((p) => p.kind === kind);
  if (d?.role) return d.role;
  if (kind === "input_device") return "source";
  if (kind === "output_device" || kind === "monitor") return "sink";
  return "processor";
}

const endpointsReady = computed(() =>
  state.config.nodes.some(
    (n) => roleOf(n.kind) === "source" && n.enabled && n.options?.device_id,
  ),
);

const processingOn = computed(
  () => !!(state.config.audioProcessingOn || state.running),
);

function onToggleProcessing() {
  if (!processingOn.value && !endpointsReady.value) return;
  pipeline.setAudioProcessing(!processingOn.value);
}

async function checkVbCable() {
  try {
    vbCableInstalled.value = await invoke("dn_vb_cable_available");
  } catch {
    vbCableInstalled.value = null;
  }
}

/** VB-Cable 检测结果弹窗 */
const showVbDialog = ref(false);
const vbText = computed(() => {
  if (vbCableInstalled.value === true)
    return "已检测到 VB-Cable 虚拟声卡：把输出设备选为 CABLE Input，其他软件麦克风选 CABLE Output 即可获得降噪后声音。";
  if (vbCableInstalled.value === false)
    return "未检测到 VB-Cable 虚拟声卡。需要让会议/直播软件用上降噪后的麦克风时，请先安装 VB-Cable。";
  return "正在检测 VB-Cable…";
});
async function openVbDialog() {
  showVbDialog.value = true;
  vbCableInstalled.value = null;
  await checkVbCable();
}

function fmtDb(v) {
  const n = Number(v);
  if (!Number.isFinite(n) || n <= -59.9) return "-60.0 dB";
  return `${n.toFixed(1)} dB`;
}

/** 先画外壳再挂流水线，避免 init 阻塞首屏 */
const pipelineReady = ref(false);

let unlistenTray = null;
let unlistenFallback = null;
/** 降噪模型回退提示（自动消失） */
const fallbackToast = ref("");
let fallbackTimer = 0;

onMounted(async () => {
  try {
    await pipeline.init({ autostart: true });
  } catch {}
  pipelineReady.value = true;
  checkVbCable();

  // 托盘菜单启停：统一走前端，保证状态与偏好持久化一致
  try {
    unlistenTray = await listen("tray-set-processing", (event) => {
      pipeline.setAudioProcessing(!!event.payload);
    });
  } catch {}

  // 降噪模型加载失败回退（如 PureVox → RNNoise）
  try {
    unlistenFallback = await listen("denoise-fallback", (event) => {
      const p = event.payload || {};
      fallbackToast.value = `${p.requested || "所选模型"} 加载失败，已回退 ${p.actual || "RNNoise"}`;
      if (fallbackTimer) clearTimeout(fallbackTimer);
      fallbackTimer = setTimeout(() => {
        fallbackToast.value = "";
      }, 6000);
    });
  } catch {}
});

onUnmounted(() => {
  try {
    unlistenTray?.();
  } catch {}
  try {
    unlistenFallback?.();
  } catch {}
  if (fallbackTimer) clearTimeout(fallbackTimer);
});
</script>

<template>
  <div class="denoise-root box-border flex h-full w-full flex-col overflow-hidden text-[#f5f5f7]">
    <!-- 降噪模型回退提示 -->
    <div
      v-if="fallbackToast"
      class="pointer-events-none fixed left-1/2 top-3 z-50 -translate-x-1/2 rounded-[12px] px-4 py-2 text-[12.5px] font-medium shadow-xl"
      style="background: rgba(255, 159, 10, 0.95); color: #1c1c1e"
    >
      {{ fallbackToast }}
    </div>

    <header class="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-white/[0.08] px-4 py-3">
      <div class="flex min-w-0 items-center gap-2.5">
        <img
          src="/logo.png"
          alt="de-noise logo"
          class="h-7 w-7 shrink-0 rounded-[9px] object-cover"
          draggable="false"
        />
        <div class="flex min-w-0 items-center gap-2">
          <div class="truncate text-[15px] font-semibold tracking-tight">de-noise 降噪</div>
          <span
            class="shrink-0 rounded-full px-2.5 py-1 text-[11px] font-medium"
            :style="
              processingOn
                ? 'background: rgba(48, 209, 88, 0.18); color: #30d158'
                : 'background: rgba(120, 120, 128, 0.24); color: #98989d'
            "
          >
            {{ processingOn ? "运行中" : "已停止" }}
          </span>
        </div>
      </div>

      <div class="flex items-center gap-2">
        <button
          type="button"
          class="shrink-0 cursor-pointer rounded-full border-0 bg-white/5 px-3 py-1.5 text-[12px] font-medium text-[#0a84ff] transition-colors hover:bg-white/10"
          title="检测 VB-Cable 虚拟声卡"
          @click="openVbDialog"
        >
          检测 VB-Cable
        </button>
        <button
          type="button"
          class="cursor-pointer rounded-full border-0 px-4 py-1.5 text-[12.5px] font-semibold transition-opacity hover:opacity-90 disabled:cursor-not-allowed disabled:opacity-50"
          :style="
            processingOn
              ? 'background: rgba(255, 69, 58, 0.18); color: #ff6961'
              : 'background: #0a84ff; color: #fff'
          "
          :disabled="!endpointsReady && !processingOn"
          :title="endpointsReady ? '' : '请先在链上添加输入设备并选择麦克风'"
          @click="onToggleProcessing"
        >
          {{ processingOn ? "停止降噪" : "开始降噪" }}
        </button>
      </div>
    </header>

    <div class="denoise-scroll flex min-h-0 flex-1 flex-col overflow-hidden p-4">
      <PipelineEditor v-if="pipelineReady" class="min-h-0 flex-1" />
      <p v-else class="m-0 py-8 text-center text-[13px] text-[#8e8e93]">正在加载流水线…</p>
    </div>

    <footer class="flex shrink-0 flex-wrap items-center gap-x-5 gap-y-1 border-t border-white/[0.08] px-4 py-2 text-[11px] tabular-nums text-[#8e8e93]">
      <span>帧数 {{ stats.framesProcessed }}</span>
      <span>处理器 {{ stats.processorCount }}</span>
      <span
        v-if="state.running && state.denoiseStatus?.actual"
        :style="state.denoiseStatus.fallback ? 'color:#ffd60a' : ''"
      >
        降噪 {{ state.denoiseStatus.actual }}{{ state.denoiseStatus.fallback ? "（已回退）" : "" }}
      </span>
      <span>输入 {{ fmtDb(stats.inputDb) }}</span>
      <span>输出 {{ fmtDb(stats.outputDb) }}</span>
      <span>延迟 {{ Number(stats.latencyMs || 0).toFixed(1) }} ms</span>
    </footer>

    <!-- VB-Cable 检测结果弹窗 -->
    <div
      v-if="showVbDialog"
      class="fixed inset-0 z-50 flex items-center justify-center bg-black/55 px-4"
      @click.self="showVbDialog = false"
    >
      <div class="w-[min(420px,88vw)] rounded-[16px] p-5 shadow-2xl" style="background: #2c2c2e">
        <div class="flex items-center justify-between">
          <div class="text-[14px] font-semibold">VB-Cable 检测</div>
          <button
            type="button"
            class="cursor-pointer border-0 bg-transparent text-[18px] leading-none text-[#8e8e93] hover:text-white"
            aria-label="关闭"
            @click="showVbDialog = false"
          >
            ×
          </button>
        </div>
        <p
          class="mt-3 text-[12.5px] leading-relaxed"
          :style="{
            color:
              vbCableInstalled === true
                ? '#30d158'
                : vbCableInstalled === false
                  ? '#ffd60a'
                  : '#8e8e93',
          }"
        >
          {{ vbText }}
        </p>
        <div class="mt-4 flex justify-end">
          <button
            type="button"
            class="cursor-pointer rounded-full border-0 px-4 py-1.5 text-[12.5px] font-semibold text-white"
            style="background: #0a84ff"
            @click="showVbDialog = false"
          >
            知道了
          </button>
        </div>
      </div>
    </div>
  </div>
</template>

<style scoped>
.denoise-root {
  background: #1c1c1e;
}

.denoise-scroll {
  scrollbar-width: thin;
  scrollbar-color: rgba(255, 255, 255, 0.14) transparent;
}

.denoise-scroll::-webkit-scrollbar {
  width: 4px;
  height: 4px;
}

.denoise-scroll::-webkit-scrollbar-track,
.denoise-scroll::-webkit-scrollbar-corner,
.denoise-scroll::-webkit-scrollbar-button {
  display: none;
  background: transparent;
}

.denoise-scroll::-webkit-scrollbar-thumb {
  border-radius: 999px;
  background: rgba(255, 255, 255, 0.12);
}

.denoise-scroll::-webkit-scrollbar-thumb:hover {
  background: rgba(255, 255, 255, 0.28);
}
</style>
