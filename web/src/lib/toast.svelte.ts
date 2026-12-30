export interface ToastMessage {
  id: number;
  text: string;
  tone: 'info' | 'ok' | 'error';
}

let nextId = 1;

export const toastState = $state<{ items: ToastMessage[] }>({
  items: [],
});

export function pushToast(text: string, tone: ToastMessage['tone'] = 'info', durationMs = 2600): void {
  const id = nextId++;
  toastState.items = [...toastState.items.slice(-3), { id, text, tone }];
  window.setTimeout(() => {
    toastState.items = toastState.items.filter((t) => t.id !== id);
  }, durationMs);
}

export function dismissToast(id: number): void {
  toastState.items = toastState.items.filter((t) => t.id !== id);
}
