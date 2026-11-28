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

function fmtDb(v) {
  const n = Number(v);
  if (!Number.isFinite(n) || n <= -59.9) return "-60.0 dB";
  return `${n.toFixed(1)} dB`;
}

/** 先画外壳再挂流水线，避免 init 阻塞首屏 */
const pipelineReady = ref(false);

let unlistenTray = null;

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
});

onUnmounted(() => {
  try {
    unlistenTray?.();
  } catch {}
});
</script>

<template>
  <div class="denoise-root box-border flex h-full w-full flex-col overflow-hidden text-[#f5f5f7]">
    <header class="flex shrink-0 flex-wrap items-center justify-between gap-3 border-b border-white/[0.08] px-4 py-3">
      <div class="flex min-w-0 items-center gap-2.5">
        <span
          class="flex h-7 w-7 shrink-0 items-center justify-center rounded-[9px] text-white"
          style="background: #0a84ff"
          aria-hidden="true"
        >
          <svg viewBox="0 0 24 24" fill="none" stroke="currentColor" stroke-width="1.6" stroke-linecap="round" stroke-linejoin="round" class="h-4 w-4">
            <circle cx="12" cy="12" r="9" />
            <rect x="9.4" y="5.5" width="5.2" height="7.6" rx="2.6" />
            <path d="M12 13.1v2.9" />
            <path d="M9 19h6" />
            <path d="M5.8 11.6h1.6l1.2-2.2 1.4 4.4 1.6-6.2 1.4 4.2 1.2-2.2h1.6" />
          </svg>
        </span>
        <div class="min-w-0">
          <div class="truncate text-[15px] font-semibold tracking-tight">dmdenoise 降噪</div>
          <div class="truncate text-[11px] text-[#8e8e93]">RNNoise / DeepFilterNet3 实时麦克风降噪</div>
        </div>
      </div>

      <div class="flex items-center gap-2">
        <span
          class="rounded-full px-2.5 py-1 text-[11px] font-medium"
          :style="
            processingOn
              ? 'background: rgba(48, 209, 88, 0.18); color: #30d158'
              : 'background: rgba(120, 120, 128, 0.24); color: #98989d'
          "
        >
          {{ processingOn ? "运行中" : "已停止" }}
        </span>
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

    <!-- VB-Cable 检测提示 -->
    <div class="shrink-0 px-4 pt-3">
      <div class="flex items-center gap-3 rounded-[14px] px-3.5 py-2.5" style="background: rgba(44, 44, 46, 0.88)">
        <div class="flex min-w-0 flex-1 items-center gap-2">
          <button
            type="button"
            class="shrink-0 cursor-pointer border-0 bg-transparent p-0 text-[13px] font-medium text-[#0a84ff] transition-opacity hover:opacity-80 focus:outline-none"
            @click="checkVbCable"
          >
            检测 VB-Cable
          </button>
          <span
            class="min-w-0 flex-1 text-[12px] leading-relaxed"
            :style="{
              color:
                vbCableInstalled === true
                  ? '#30d158'
                  : vbCableInstalled === false
                    ? '#ffd60a'
                    : '#8e8e93',
            }"
          >
            <template v-if="vbCableInstalled === true">
              已检测到 VB-Cable 虚拟声卡：把输出设备选为 CABLE Input，其他软件麦克风选 CABLE Output 即可获得降噪后声音
            </template>
            <template v-else-if="vbCableInstalled === false">
              未检测到 VB-Cable 虚拟声卡。需要让会议/直播软件用上降噪后的麦克风时，请先安装 VB-Cable
            </template>
            <template v-else>
              点击检测 VB-Cable 是否已安装
            </template>
          </span>
        </div>
      </div>
    </div>

    <div class="denoise-scroll flex min-h-0 flex-1 flex-col overflow-hidden p-4">
      <PipelineEditor v-if="pipelineReady" class="min-h-0 flex-1" />
      <p v-else class="m-0 py-8 text-center text-[13px] text-[#8e8e93]">正在加载流水线…</p>
    </div>

    <footer class="flex shrink-0 flex-wrap items-center gap-x-5 gap-y-1 border-t border-white/[0.08] px-4 py-2 text-[11px] tabular-nums text-[#8e8e93]">
      <span>帧数 {{ stats.framesProcessed }}</span>
      <span>处理器 {{ stats.processorCount }}</span>
      <span>输入 {{ fmtDb(stats.inputDb) }}</span>
      <span>输出 {{ fmtDb(stats.outputDb) }}</span>
      <span>延迟 {{ Number(stats.latencyMs || 0).toFixed(1) }} ms</span>
    </footer>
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
