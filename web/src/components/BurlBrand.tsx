import appIconUrl from "../assets/brand/burl-app-icon.svg";
import markMonoWhiteUrl from "../assets/brand/burl-mark-mono-white.svg";
import markSimpleUrl from "../assets/brand/burl-mark-simple.svg";
import wordmarkOnDarkUrl from "../assets/brand/burl-wordmark-on-dark.svg";

interface MarkProps {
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
  const src = variant === "mono-white" ? markMonoWhiteUrl : markSimpleUrl;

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
}

export function BurlAppIcon({ size = 64, className = "" }: AppIconProps) {
  return (
    <img
      src={appIconUrl}
      width={size}
      height={size}
      alt="Burl"
      draggable={false}
      className={`shrink-0 select-none ${className}`}
    />
  );
}

interface WordmarkProps {
  /** Pixel height of the wordmark SVG (164:71 aspect ratio). */
  height?: number;
}

export function BurlWordmark({ height = 18 }: WordmarkProps) {
  const width = Math.round((height * 164) / 71);
  return (
    <img
      src={wordmarkOnDarkUrl}
      width={width}
      height={height}
      alt="Burl"
      draggable={false}
      className="shrink-0 select-none"
    />
  );
}

interface LockupProps {
  height?: number;
}

export function BurlLockup({ height = 28 }: LockupProps) {
  const wordmarkHeight = Math.round(height * 0.6);
  return (
    <span className="inline-flex items-center gap-2 select-none">
      <BurlMark size={height} decorative />
      <BurlWordmark height={wordmarkHeight} />
    </span>
  );
}
