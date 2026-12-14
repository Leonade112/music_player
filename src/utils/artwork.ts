/**
 * 低饱和度莫兰迪 / 胶片质感封面调色板映射。
 * 避免刺眼的高饱和度纯色块渐变，让占位专辑封面在浅色与深色模式下都清爽耐看。
 */
const SOFT_PALETTES: Record<string, string> = {
  "mock-001": "linear-gradient(145deg, #7fb59d 0%, #568976 100%)",
  "mock-002": "linear-gradient(145deg, #6e88a9 0%, #465b78 100%)",
  "mock-003": "linear-gradient(145deg, #7ca3a1 0%, #4d7372 100%)",
  "mock-004": "linear-gradient(145deg, #8b82a8 0%, #585074 100%)",
  "mock-005": "linear-gradient(145deg, #739eb5 0%, #497288 100%)",
  "mock-006": "linear-gradient(145deg, #bda07c 0%, #8c6f50 100%)",
  "pl-focus": "linear-gradient(145deg, #7ba892 0%, #4c7464 100%)",
  "pl-rain": "linear-gradient(145deg, #779ea3 0%, #4a6c73 100%)",
  "pl-late-night": "linear-gradient(145deg, #7f84a8 0%, #4b5071 100%)",
  "daily-30": "linear-gradient(145deg, #89b09a 0%, #557e6b 100%)",
};

export function getSoftCoverBackground(id: string, fallbackA?: string, fallbackB?: string): string {
  if (SOFT_PALETTES[id]) {
    return SOFT_PALETTES[id];
  }
  if (fallbackA && fallbackB) {
    return `linear-gradient(145deg, ${fallbackA}cc 0%, ${fallbackB}dd 100%)`;
  }
  return "linear-gradient(145deg, #7da896 0%, #507668 100%)";
}
