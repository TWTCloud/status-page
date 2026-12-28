/**
 * The colour chosen by the owner of the page. Buttons keep it as it is, under black or white
 * text, whichever reads best. Links and text move towards black or white until they reach
 * 4.5:1 on the backgrounds of each theme.
 */
type Rgb = [number, number, number];

const parse = (color: string) => [1, 3, 5].map((start) => parseInt(color.slice(start, start + 2), 16)) as Rgb;
const format = (rgb: Rgb) => `#${rgb.map((channel) => Math.round(channel).toString(16).padStart(2, "0")).join("")}`;

function luminance(rgb: Rgb): number {
  const [red, green, blue] = rgb.map((channel) => {
    const value = channel / 255;
    return value <= 0.04045 ? value / 12.92 : ((value + 0.055) / 1.055) ** 2.4;
  }) as Rgb;
  return 0.2126 * red + 0.7152 * green + 0.0722 * blue;
}

export function contrast(one: string, other: string): number {
  const [dark, light] = [luminance(parse(one)), luminance(parse(other))].sort((a, b) => a - b) as [number, number];
  return (light + 0.05) / (dark + 0.05);
}

/** The least favourable background behind a link, in each theme. */
export const backgrounds = { light: "#f0f0f0", dark: "#2a2a2a" };
const extreme = { light: "#000000", dark: "#ffffff" };

function readable(color: string, theme: "light" | "dark"): string {
  const [from, to] = [parse(color), parse(extreme[theme])];
  for (let share = 0; share < 1; share += 0.04) {
    const shade = format(from.map((channel, index) => channel + (to[index]! - channel) * share) as Rgb);
    if (contrast(shade, backgrounds[theme]) >= 4.5) return shade;
  }
  return extreme[theme];
}

/** The custom properties of `status.css`, or null to keep the black and white of the page. */
export function accent(value: unknown): Record<string, string> | null {
  if (typeof value !== "string" || !/^#[a-f0-9]{6}$/i.test(value)) return null;
  return {
    "--accent-fill": value,
    "--accent-ink": contrast(value, "#ffffff") >= 4.5 ? "#ffffff" : "#000000",
    "--accent-light": readable(value, "light"),
    "--accent-dark": readable(value, "dark"),
  };
}
