export type McpAccess = "ReadOnly" | "Edit" | "Delete";

export interface McpToken {
    id: number;
    name: string;
    access: McpAccess;
    created_at: string;
    last_used: string | null;
}

export interface McpStatus {
    enabled: boolean;
    url: string | null;
    error: string | null;
}

export interface CreatedMcpToken {
    token: McpToken;
    raw_token: string;
}

// The URL ends up inside double quotes in a shell command that the user pastes.
// Only printable ASCII, because PowerShell also takes typographic quotes as quotes. Bash replaces "!" with earlier commands
export function isShellSafeUrl(url: string | null | undefined): url is string {
    return !!url && /^https?:\/\/[\x21-\x7e]+$/i.test(url) && !/["`$\\!]/.test(url);
}

// The token ends up in the same command, and may come from any server
export function isRawToken(rawToken: string): boolean {
    return /^mesh_[0-9a-f]{64}$/.test(rawToken);
}

export const IMcpApi = Symbol("IMcpApi");

export interface IMcpApi {
    // True when this app runs the MCP listener itself and can turn it on and off
    readonly hasLocalListener: boolean;
    getStatus(): Promise<McpStatus>;
    getTokens(): Promise<McpToken[]>;
    createToken(name: string, access: McpAccess): Promise<CreatedMcpToken>;
    deleteToken(token: McpToken): Promise<void>;
}
