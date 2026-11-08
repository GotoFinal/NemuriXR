// Headset constants shared by the quick card and the Brightness view. The
// Bigscreen Beyond numbers are OyasumiVR's (bigscreen-beyond-hardware-
// brightness-control-driver.ts, bigscreen-beyond-fan-automation.service.ts);
// the engine enforces them — these only drive the UI.

/** Beyond brightness above this is overdrive (OyasumiVR `overdriveThreshold`). */
export const BEYOND_OVERDRIVE = 100;
/** Above this Bigscreen doesn't support it (OyasumiVR `riskThreshold`). */
export const BEYOND_RISK = 150;
/** The hardware maximum. */
export const BEYOND_HW_MAX = 237;
/** The lowest fan speed Bigscreen supports (OyasumiVR `MIN_SAFE_FAN_SPEED`). */
export const BEYOND_MIN_SAFE_FAN = 40;

export const CCT_MIN = 1000;
export const CCT_MAX = 10000;
export const CCT_NEUTRAL = 6600;
export const CCT_STEP = 50;
/** Like OyasumiVR's slider: values this close to neutral snap to it. */
export const CCT_SNAP = 400;

export const FAN_WARNING =
  "Bigscreen doesn't support fan speeds below 40 %: the headset could overheat and be damaged. Turn this off only at your own risk.";
export const OVERDRIVE_FAN_WARNING =
  "Mimics the safe fan behaviour of the official Bigscreen Beyond driver. Turn this off only at your own risk.";
export const BRIGHTNESS_WARNING =
  "Brightness above 150 % isn't supported by Bigscreen and might damage your headset. Turn this off only at your own risk.";

/** Snap to neutral near 6600 K and to the 50 K step. */
export function snapCct(k: number): number {
  if (Math.abs(k - CCT_NEUTRAL) <= CCT_SNAP) return CCT_NEUTRAL;
  return Math.min(CCT_MAX, Math.max(CCT_MIN, Math.round(k / CCT_STEP) * CCT_STEP));
}

/** RGB gains 0..1 for a temperature — the engine's curve (Tanner Helland). */
export function cctGains(kelvin: number): [number, number, number] {
  const t = Math.min(CCT_MAX, Math.max(CCT_MIN, kelvin)) / 100;
  const c = (v: number) => Math.min(255, Math.max(0, v)) / 255;
  const r = t <= 66 ? 1 : c(329.698727446 * Math.pow(t - 60, -0.1332047592));
  const g = t <= 66 ? c(99.4708025861 * Math.log(t) - 161.1195681661) : c(288.1221695283 * Math.pow(t - 60, -0.0755148492));
  const b = t >= 66 ? 1 : t <= 19 ? 0 : c(138.5177312231 * Math.log(t - 10) - 305.0447927307);
  return [r, g, b];
}

/** A slider track running from warm to cool, in the curve's colours. */
export const CCT_TRACK = (() => {
  const stops: string[] = [];
  for (let i = 0; i <= 8; i++) {
    const k = CCT_MIN + ((CCT_MAX - CCT_MIN) * i) / 8;
    const [r, g, b] = cctGains(k);
    stops.push(`rgb(${Math.round(r * 255)} ${Math.round(g * 255)} ${Math.round(b * 255)}) ${(i / 8) * 100}%`);
  }
  return `linear-gradient(90deg, ${stops.join(", ")})`;
})();

/** The color temperature status as a short line (null when it works). */
export function cctNote(status: string | undefined): string | null {
  switch (status) {
    case "unsupported":
      return "Needs the NemuriXR Monado build";
    case "no_monado":
      return "Needs Monado (no libmonado found)";
    case "waiting":
      return "Applies when Monado starts";
    default:
      return null;
  }
}

export const cctAvailable = (status: string | undefined) => status === "ready" || status === "waiting";
