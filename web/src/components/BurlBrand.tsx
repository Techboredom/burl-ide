import appIconUrl from "../assets/brand/burl-app-icon.svg";
import lockupOnDarkUrl from "../assets/brand/burl-lockup-on-dark.svg";
import markMonoWhiteUrl from "../assets/brand/burl-mark-mono-white.svg";
import markSimpleUrl from "../assets/brand/burl-mark-simple.svg";
import markUrl from "../assets/brand/burl-mark.svg";
import wordmarkOnDarkUrl from "../assets/brand/burl-wordmark-on-dark.svg";

interface MarkProps {
  /** Pixel diameter of the mark. Automatically selects the simple mark below 64px per brand guidelines. */
  size?: number;
  variant?: "color" | "mono-white";
  className?: string;
  decorative?: boolean;
}

export function BurlMark({
  size = 28,
  variant = "color",
  className = "",
  decorative = false,
}: MarkProps) {
  const src =
    variant === "mono-white"
      ? markMonoWhiteUrl
      : size < 64
        ? markSimpleUrl
        : markUrl;

  return (
    <img
      src={src}
      width={size}
      height={size}
      alt={decorative ? "" : "Burl"}
      aria-hidden={decorative || undefined}
      draggable={false}
      className={`shrink-0 select-none ${className}`}
    />
  );
}

interface AppIconProps {
  size?: number;
  className?: string;
  decorative?: boolean;
}

export function BurlAppIcon({
  size = 64,
  className = "",
  decorative = false,
}: AppIconProps) {
  return (
    <img
      src={appIconUrl}
      width={size}
      height={size}
      alt={decorative ? "" : "Burl"}
      aria-hidden={decorative || undefined}
      draggable={false}
      className={`shrink-0 select-none ${className}`}
    />
  );
}

interface WordmarkProps {
  /** Pixel height of the wordmark SVG (164:71 aspect ratio). */
  height?: number;
  className?: string;
  decorative?: boolean;
}

export function BurlWordmark({
  height = 18,
  className = "",
  decorative = false,
}: WordmarkProps) {
  const width = Math.round((height * 164) / 71);
  return (
    <img
      src={wordmarkOnDarkUrl}
      width={width}
      height={height}
      alt={decorative ? "" : "Burl"}
      aria-hidden={decorative || undefined}
      draggable={false}
      className={`shrink-0 select-none ${className}`}
    />
  );
}

interface LockupProps {
  /** Pixel height of the lockup. Uses the simplified mark + wordmark below 64px per brand guidelines. */
  height?: number;
  className?: string;
}

export function BurlLockup({ height = 28, className = "" }: LockupProps) {
  if (height >= 64) {
    const width = Math.round((height * 324) / 120);
    return (
      <img
        src={lockupOnDarkUrl}
        width={width}
        height={height}
        alt="Burl"
        draggable={false}
        className={`shrink-0 select-none ${className}`}
      />
    );
  }

  const wordmarkHeight = Math.round(height * 0.6);
  return (
    <span className={`inline-flex items-center gap-2 select-none ${className}`}>
      <BurlMark size={height} decorative />
      <BurlWordmark height={wordmarkHeight} />
    </span>
  );
}
