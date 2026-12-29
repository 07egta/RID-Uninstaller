<script setup lang="ts" generic="T extends string">
import { computed, nextTick, onUnmounted, ref, useId } from "vue";
import { listPlace } from "./ui";

const props = defineProps<{
  options: { value: T; label: string; searchText?: string }[];
  disabled?: boolean;
  label?: string;
  searchLabel?: string;
  emptyLabel?: string;
}>();
const model = defineModel<T>({ required: true });
const open = ref(false);
const active = ref(0);
const trigger = ref<HTMLButtonElement>();
const popup = ref<HTMLElement>();
const searchBox = ref<HTMLInputElement>();
const query = ref("");
const id = useId();
const current = computed(() => props.options.find((o) => o.value === model.value));
const shown = computed(() => {
  const words = query.value.toLocaleLowerCase().trim().split(/\s+/).filter(Boolean);
  if (!words.length) return props.options;
  return props.options.filter((option) => {
    const searchable = `${option.label} ${option.searchText ?? ""}`.toLocaleLowerCase();
    return words.every((word) => searchable.includes(word));
  });
});
const place = ref<Record<string, string>>({});

function position() {
  const searchHeight = props.searchLabel ? 38 : 0;
  if (trigger.value) {
    place.value = listPlace(trigger.value, Math.min(props.options.length * 28 + 8 + searchHeight, 320), props.searchLabel ? 320 : undefined);
  }
}

/** Anything that moves the trigger moves it away from the list: the list closes. */
function onOutsideScroll(e: Event) {
  if (!popup.value?.contains(e.target as Node)) close();
}

function close() {
  open.value = false;
  removeEventListener("scroll", onOutsideScroll, true);
  removeEventListener("resize", close);
}

function toggle() {
  if (props.disabled) return;
  if (open.value) return close();
  query.value = "";
  active.value = Math.max(0, props.options.findIndex((o) => o.value === model.value));
  position();
  open.value = true;
  addEventListener("scroll", onOutsideScroll, true);
  addEventListener("resize", close);
  nextTick(() => {
    searchBox.value?.focus({ preventScroll: true });
    reveal();
  });
}

function reveal() {
  document.getElementById(`${id}-${active.value}`)?.scrollIntoView({ block: "nearest" });
}

function pick(value: T) {
  model.value = value;
  close();
  trigger.value?.focus();
}

function onKey(e: KeyboardEvent) {
  if (e.isComposing) return;
  const searching = e.target === searchBox.value;
  if (searching && !["ArrowDown", "ArrowUp", "Enter", "Escape"].includes(e.key)) return;
  const opens = ["ArrowDown", "ArrowUp", "Enter", " "].includes(e.key);
  if (!open.value) {
    if (opens) {
      e.preventDefault();
      toggle();
    }
    return;
  }
  if (e.key === "Tab") return close();
  if (e.key !== "Escape" && e.key !== "Home" && e.key !== "End" && !opens) return;
  // Handled here, so that Esc closes the list and not the dialog around it.
  e.preventDefault();
  e.stopPropagation();
  const n = shown.value.length;
  if (e.key === "Escape") {
    close();
    trigger.value?.focus();
    return;
  }
  if (!n) return;
  if (e.key === "ArrowDown") active.value = (active.value + 1) % n;
  else if (e.key === "ArrowUp") active.value = (active.value + n - 1) % n;
  else if (e.key === "Home") active.value = 0;
  else if (e.key === "End") active.value = n - 1;
  else return pick(shown.value[active.value].value);
  nextTick(reveal);
}

function onFocusOut(e: FocusEvent) {
  if (!(e.currentTarget as HTMLElement).contains(e.relatedTarget as Node | null)) close();
}

/** A press on the scroll bar would take the focus out of the list, which closes it. */
function keepFocus(e: MouseEvent) {
  if (e.target !== searchBox.value) e.preventDefault();
}

onUnmounted(close);
</script>

<template>
  <div class="select" :class="{ open }" @focusout="onFocusOut">
    <button
      ref="trigger"
      type="button"
      class="select-trigger"
      role="combobox"
      aria-haspopup="listbox"
      :aria-expanded="open"
      :aria-controls="open ? id : undefined"
      :aria-activedescendant="open && shown[active] ? `${id}-${active}` : undefined"
      :aria-label="label ? `${label}: ${current?.label ?? ''}` : current?.label"
      :disabled="disabled"
      :title="current?.label"
      @click="toggle"
      @keydown="onKey"
    >
      <span>{{ current?.label }}</span>
      <svg viewBox="0 0 16 16" aria-hidden="true"><path d="M4.5 6.5 8 10l3.5-3.5" /></svg>
    </button>
    <Transition name="pop">
      <div v-if="open" ref="popup" class="select-list" :class="{ searchable: searchLabel }" :style="place" @mousedown="keepFocus">
        <div v-if="searchLabel" class="select-search">
          <input
            ref="searchBox"
            v-model="query"
            class="input"
            type="search"
            autocomplete="off"
            role="combobox"
            aria-autocomplete="list"
            aria-expanded="true"
            :aria-controls="id"
            :aria-activedescendant="shown[active] ? `${id}-${active}` : undefined"
            :aria-label="searchLabel"
            :placeholder="searchLabel"
            @input="active = 0"
            @keydown="onKey"
          />
        </div>
        <ul :id="id" class="select-options" role="listbox">
          <li
            v-for="(o, i) in shown"
            :id="`${id}-${i}`"
            :key="o.value"
            role="option"
            :aria-selected="o.value === model"
            :class="{ active: i === active }"
            :title="o.label"
            @mouseenter="active = i"
            @mousedown.prevent="pick(o.value)"
          >
            {{ o.label }}
          </li>
          <li v-if="!shown.length && emptyLabel" role="presentation">{{ emptyLabel }}</li>
        </ul>
      </div>
    </Transition>
  </div>
</template>
