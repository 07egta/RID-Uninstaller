<script setup lang="ts">
import { onMounted, onUnmounted, ref, watch } from "vue";
import { t } from "./i18n";
import { type Toast, toast } from "./ui";

/** Good news that needs no answer: it leaves by itself, but not while it is pointed at, nor while the window is in the background and nobody can have read it. */
const SECONDS = 7;
const held = ref(false);
const focused = ref(document.hasFocus());
let timer = 0;

function restart() {
  clearTimeout(timer);
  if (toast.value && !held.value && focused.value) timer = window.setTimeout(close, SECONDS * 1000);
}

function close() {
  toast.value = null;
  held.value = false;
}

function act(action: Toast["actions"][number]) {
  close();
  action.run();
}

const onFocus = () => (focused.value = true);
const onBlur = () => (focused.value = false);
watch([toast, held, focused], restart);
onMounted(() => {
  addEventListener("focus", onFocus);
  addEventListener("blur", onBlur);
});
onUnmounted(() => {
  clearTimeout(timer);
  removeEventListener("focus", onFocus);
  removeEventListener("blur", onBlur);
});
</script>

<template>
  <div class="toast-dock" role="status">
    <Transition name="toast">
      <div v-if="toast" :key="toast.id" class="toast" @mouseenter="held = true" @mouseleave="held = false" @focusin="held = true" @focusout="held = false">
        <svg class="toast-mark" viewBox="0 0 16 16" aria-hidden="true"><path d="M4.8 8.3l2.2 2.2 4.3-4.8" /></svg>
        <div class="toast-body">
          <p class="toast-title">{{ toast.title }}</p>
          <p class="note">{{ toast.text }}</p>
          <div v-if="toast.actions.length" class="toast-actions">
            <button v-for="a in toast.actions" :key="a.label" type="button" class="link" @click="act(a)">{{ a.label }}</button>
          </div>
        </div>
        <button type="button" class="toast-close" :title="t('btn.close')" :aria-label="t('btn.close')" @click="close">
          <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 4.5l7 7M11.5 4.5l-7 7" /></svg>
        </button>
      </div>
    </Transition>
  </div>
</template>
