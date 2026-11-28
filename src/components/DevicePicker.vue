<script setup>
import { computed, onMounted, onUnmounted, ref, watch } from "vue";

const props = defineProps({
  devices: { type: Array, default: () => [] },
  modelValue: { type: String, default: "" },
});

const emit = defineEmits(["update:modelValue", "open"]);

const open = ref(false);
const rootEl = ref(null);

const selectedLabel = computed(() => {
  if (!props.modelValue) {
    return props.devices?.length ? "请选择设备" : "暂无可用设备";
  }
  const d = (props.devices || []).find((x) => x.id === props.modelValue);
  return d?.name || props.modelValue;
});

/** 空选或已失效时，自动落到默认/第一台，不允许「未选择」 */
function ensureDeviceSelected() {
  const list = props.devices || [];
  if (!list.length) return;
  const stillValid = list.some((d) => d.id === props.modelValue);
  if (props.modelValue && stillValid) return;
  const pick = list.find((d) => d.isDefault) || list[0];
  if (pick?.id) emit("update:modelValue", pick.id);
}

watch(
  () => [props.devices, props.modelValue],
  () => ensureDeviceSelected(),
  { deep: true, immediate: true },
);

function toggle() {
  if (!open.value) {
    emit("open");
    ensureDeviceSelected();
    open.value = true;
  } else {
    open.value = false;
  }
}

function pick(id) {
  if (!id) return;
  emit("update:modelValue", id);
  open.value = false;
}

function onDocPointerDown(e) {
  if (!open.value) return;
  if (rootEl.value && !rootEl.value.contains(e.target)) {
    open.value = false;
  }
}

onMounted(() => {
  document.addEventListener("pointerdown", onDocPointerDown, true);
});
onUnmounted(() => {
  document.removeEventListener("pointerdown", onDocPointerDown, true);
});
</script>

<template>
  <div ref="rootEl" class="relative">
    <button
      type="button"
      class="flex w-full cursor-pointer items-center gap-1 rounded border border-white/10 bg-neutral-900 px-2 py-1 text-left text-[11px] text-gray-200 outline-none hover:border-white/20 focus:border-sky-400/60"
      :title="selectedLabel"
      @click="toggle"
    >
      <span class="min-w-0 flex-1 truncate">{{ selectedLabel }}</span>
      <span class="shrink-0 text-gray-500" aria-hidden="true">▾</span>
    </button>

    <div
      v-if="open"
      class="absolute left-0 right-0 z-30 mt-1 max-h-52 overflow-y-auto rounded-md border border-white/15 bg-neutral-950 py-1 shadow-xl"
      role="listbox"
    >
      <button
        v-for="d in devices"
        :key="d.id"
        type="button"
        class="flex w-full cursor-pointer items-start gap-1.5 px-2.5 py-1.5 text-left text-[11px] text-gray-200 hover:bg-white/5"
        :class="{ 'bg-sky-500/15 text-sky-200': modelValue === d.id }"
        :title="d.name"
        role="option"
        @click="pick(d.id)"
      >
        <span class="min-w-0 flex-1 break-words leading-snug">{{ d.name }}</span>
        <span
          v-if="d.isDefault"
          class="shrink-0 rounded bg-white/10 px-1 py-px text-[9px] text-gray-400"
        >默认</span>
      </button>
      <p
        v-if="!devices?.length"
        class="m-0 px-2.5 py-2 text-[11px] text-gray-500"
      >
        未检测到设备，可再点一次刷新
      </p>
    </div>
  </div>
</template>
