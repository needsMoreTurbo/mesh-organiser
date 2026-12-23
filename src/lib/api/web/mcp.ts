import { isShellSafeUrl, type CreatedMcpToken, type IMcpApi, type McpAccess, type McpStatus, type McpToken } from "../shared/mcp_api";
import { HttpMethod, type IServerRequestApi } from "../shared/server_request_api";

export class WebMcpApi implements IMcpApi {
    readonly hasLocalListener = false;
    private requestApi : IServerRequestApi;

    constructor(requestApi : IServerRequestApi) {
        this.requestApi = requestApi;
    }

    async getStatus(): Promise<McpStatus> {
        let status = await this.requestApi.request<McpStatus>("/mcp/status", HttpMethod.GET);

        // Older servers may answer with something else entirely
        if (typeof status?.enabled !== "boolean") {
            throw new Error("Server does not support MCP");
        }

        return {
            ...status,
            url: isShellSafeUrl(status.url) ? status.url : new URL(`${this.requestApi.baseUrl.replace(/\/+$/, "")}/mcp`).href,
        };
    }

    async getTokens(): Promise<McpToken[]> {
        return await this.requestApi.request<McpToken[]>("/mcp/tokens", HttpMethod.GET);
    }

    async createToken(name: string, access: McpAccess): Promise<CreatedMcpToken> {
        return await this.requestApi.request<CreatedMcpToken>("/mcp/tokens", HttpMethod.POST, {
            name: name,
            access: access
        });
    }

    async deleteToken(token: McpToken): Promise<void> {
        await this.requestApi.request<void>(`/mcp/tokens/${token.id}`, HttpMethod.DELETE);
    }
}
