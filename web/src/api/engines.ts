import type { AgentKind, DaemonInfo, NativeEngineStatus } from "./client";

export interface NativeEngineSpec {
  id: string;
  kind: AgentKind;
  label: string;
  shortLabel: string;
  meta: string;
  provider: string;
  defaultCommand: string;
  tuiCommand: string;
  isAcp: boolean;
}

export const NATIVE_ENGINE_SPECS: NativeEngineSpec[] = [
  {
    id: "claude",
    kind: "claude_bridge",
    label: "Claude Code",
    shortLabel: "Claude",
    meta: "Native glibc",
    provider: "claude-bridge",
    defaultCommand: "native_glibc",
    tuiCommand: "claude",
    isAcp: false,
  },
  {
    id: "opencode",
    kind: "open_code_acp",
    label: "OpenCode",
    shortLabel: "OpenCode",
    meta: "ACP v1 & TUI",
    provider: "opencode",
    defaultCommand: "opencode acp",
    tuiCommand: "opencode",
    isAcp: true,
  },
  {
    id: "agy",
    kind: "agy_cli",
    label: "AGY CLI",
    shortLabel: "AGY",
    meta: "Antigravity ACP",
    provider: "agy",
    defaultCommand: "agy acp",
    tuiCommand: "agy",
    isAcp: true,
  },
  {
    id: "codex",
    kind: "codex_cli",
    label: "Codex CLI",
    shortLabel: "Codex",
    meta: "OpenAI static",
    provider: "codex",
    defaultCommand: "codex",
    tuiCommand: "codex",
    isAcp: false,
  },
  {
    id: "hermes",
    kind: "hermes_cli",
    label: "Hermes Agent",
    shortLabel: "Hermes",
    meta: "Nous Research · ACP",
    provider: "hermes",
    defaultCommand: "hermes-acp",
    tuiCommand: "hermes",
    isAcp: true,
  },
];

export const FLAGSHIP_ENGINE_IDS = new Set(["claude", "opencode", "agy", "codex"]);

export function engineSpecForKind(kind: AgentKind | undefined | null): NativeEngineSpec | undefined {
  if (!kind) return undefined;
  return NATIVE_ENGINE_SPECS.find((e) => e.kind === kind);
}

export function isAcpAgentKind(kind: AgentKind | undefined | null): boolean {
  if (!kind) return false;
  if (kind === "generic_acp") return true;
  return !!engineSpecForKind(kind)?.isAcp;
}

export function isNativeCliKind(kind: AgentKind | undefined | null): boolean {
  return !!engineSpecForKind(kind);
}

export function defaultConfigForKind(kind: AgentKind): { provider: string; command: string } {
  const spec = engineSpecForKind(kind);
  if (spec) {
    return { provider: spec.provider, command: spec.defaultCommand };
  }
  switch (kind) {
    case "direct_llm":
      return { provider: "anthropic", command: "" };
    case "generic_acp":
      return { provider: "acp", command: "" };
    case "pty_terminal":
      return { provider: "shell", command: "" };
    default:
      return { provider: "anthropic", command: "" };
  }
}

export function isEngineReady(
  kind: AgentKind,
  info: DaemonInfo | null | undefined,
  engines: NativeEngineStatus[] | undefined
): boolean {
  if (kind === "direct_llm" || kind === "pty_terminal" || kind === "generic_acp") {
    return true;
  }
  const match = engines?.find((e) => e.agent_kind === kind);
  if (match) return match.installed;
  if (kind === "claude_bridge") return !!info?.claude_native?.claude_installed;
  if (kind === "open_code_acp") return !!info?.opencode_available;
  if (kind === "agy_cli") return !!info?.agy_native?.installed;
  if (kind === "codex_cli") return !!info?.codex_native?.installed;
  return false;
}
