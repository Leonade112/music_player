import type { SpectrumFramePayload } from "../types/protocol";

type SpectrumListener = (frame: SpectrumFramePayload) => void;

const EMPTY_FRAME: SpectrumFramePayload = {
  bands: new Array(30).fill(0),
  active: false,
};

/**
 * 零 React 重渲染的高频频谱订阅总线。
 *
 * 后端推送 `app://spectrum-frame` 时直接分发给 Canvas 渲染器回调，
 * 不经过 React state 或主 Store，从根本上杜绝高频频谱帧引发组件树 Diff。
 */
class SpectrumBus {
  private listeners = new Set<SpectrumListener>();
  private latest: SpectrumFramePayload = EMPTY_FRAME;

  publish(frame: SpectrumFramePayload): void {
    this.latest = frame;
    for (const listener of this.listeners) {
      listener(frame);
    }
  }

  subscribe(listener: SpectrumListener): () => void {
    this.listeners.add(listener);
    listener(this.latest);
    return () => {
      this.listeners.delete(listener);
    };
  }

  reset(): void {
    this.publish(EMPTY_FRAME);
  }
}

export const spectrumBus = new SpectrumBus();
