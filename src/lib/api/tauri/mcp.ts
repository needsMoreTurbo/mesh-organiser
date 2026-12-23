import { invoke } from "@tauri-apps/api/core";
import type { CreatedMcpToken, IMcpApi, McpAccess, McpStatus, McpToken } from "../shared/mcp_api";

export class McpApi implements IMcpApi {
    readonly hasLocalListener = true;

    async getStatus(): Promise<McpStatus> {
        return await invoke("get_mcp_status");
    }

    async getTokens(): Promise<McpToken[]> {
        return await invoke("get_mcp_tokens");
    }

    async createToken(name: string, access: McpAccess): Promise<CreatedMcpToken> {
        return await invoke("add_mcp_token", { name: name, access: access });
    }

    async deleteToken(token: McpToken): Promise<void> {
        await invoke("delete_mcp_token", { tokenId: token.id });
    }
}
