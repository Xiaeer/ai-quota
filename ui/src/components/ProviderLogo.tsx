import type { ProviderId } from "../types/quota";

const logos: Record<ProviderId, string> = {
  // Google Antigravity Press Assets, Icon - Full Color (https://antigravity.google/press).
  antigravity: new URL("../assets/provider-logos/antigravity.svg", import.meta.url).href,
  // Codex app mark from the OpenAI VS Code extension, preserved by codex-host.
  // https://github.com/bytepioneer-ai/codex-host/blob/803730d86a4d92adc36a3b6d69789649dd265dce/packages/renderer-extension/src/assets/codex-agent.png
  codex: new URL("../assets/provider-logos/codex.png", import.meta.url).href,
};

export function ProviderLogo({ provider, size, alt = "" }: {
  provider: ProviderId;
  size: number;
  alt?: string;
}) {
  return (
    <img
      src={logos[provider]}
      width={size}
      height={size}
      alt={alt}
      draggable={false}
      data-provider-logo={provider}
      className="pointer-events-none shrink-0 object-contain"
    />
  );
}
