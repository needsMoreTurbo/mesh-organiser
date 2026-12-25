<script lang="ts">
    import { getContainer } from "$lib/api/dependency_injection";
    import { IMcpApi, isRawToken, isShellSafeUrl, type McpAccess, type McpStatus, type McpToken } from "$lib/api/shared/mcp_api";
    import Button, { buttonVariants } from "$lib/components/ui/button/button.svelte";
    import {
        Card,
        CardContent,
        CardHeader,
        CardTitle,
    } from "$lib/components/ui/card";
    import { CheckboxWithLabel } from "$lib/components/ui/checkbox/index.js";
    import { Input } from "$lib/components/ui/input/index.js";
    import { Label } from "$lib/components/ui/label/index.js";
    import * as Popover from "$lib/components/ui/popover/index.js";
    import * as Select from "$lib/components/ui/select/index.js";
    import { Separator } from "$lib/components/ui/separator/index.js";
    import { configuration } from "$lib/configuration.svelte";
    import { timeSinceDate, wait } from "$lib/utils";
    import Trash from "@lucide/svelte/icons/trash";
    import { onMount, untrack } from "svelte";
    import { toast } from "svelte-sonner";

    const mcpApi = getContainer().optional<IMcpApi>(IMcpApi);
    const isLocal = mcpApi?.hasLocalListener ?? false;

    const accessNames: Record<McpAccess, string> = {
        "ReadOnly": "Read only",
        "Edit": "Read + edit",
        "Delete": "Read, edit + delete",
    };

    // Stays null, which hides the card, when the status is unavailable
    let status = $state<McpStatus|null>(null);
    // Null until loaded
    let tokens = $state<McpToken[]|null>(null);
    let loadError = $state(false);
    const revoked = new Set<number>();
    let name = $state("");
    let access = $state<McpAccess>("Edit");
    let creating = $state(false);
    // Only ever held in memory, the backend can't show it again
    let created = $state<{ id: number, raw: string }|null>(null);
    let portError = $state(false);

    let url = $derived(isShellSafeUrl(status?.url) ? status.url : `http://127.0.0.1:${configuration.mcp_port}/mcp`);
    let command = $derived(created
        ? `claude mcp add --transport http --scope user mesh-organiser "${url}" --header "Authorization: Bearer ${created.raw}"`
        : "");

    // Claude Desktop starts a small program that passes everything on to this address.
    // The version is fixed, so that a later release doesn't get the token without anyone choosing that.
    let desktopConfig = $derived(created
        ? JSON.stringify({
            mcpServers: {
                "mesh-organiser": {
                    command: "npx",
                    // Claude Desktop on Windows breaks arguments with spaces, so the token goes through env
                    args: ["-y", "mcp-remote@0.19.1", url, "--no-oauth", ...(needsAllowHttp(url) ? ["--allow-http"] : []), "--header", "Authorization:${AUTH_HEADER}"],
                    env: { AUTH_HEADER: `Bearer ${created.raw}` },
                },
            },
        }, null, 2)
        : "");

    function needsAllowHttp(address: string) {
        const { protocol, hostname } = new URL(address);
        return protocol === "http:" && !["127.0.0.1", "localhost", "[::1]"].includes(hostname);
    }

    let statusRequest = 0;

    async function refreshStatus(): Promise<McpStatus|null> {
        const request = ++statusRequest;

        try {
            const result = await mcpApi!.getStatus();

            // A slow reply must not replace that of a newer request
            if (request === statusRequest) {
                status = result;
            }

            return result;
        }
        catch (e) {
            console.warn("MCP status is unavailable", e);
            return null;
        }
    }

    // The configuration is saved with a delay, after which the listener (re)starts
    async function refreshUntilSettled(enabled: boolean, port: number, isStale: () => boolean) {
        for (const delay of [600, 600, 1000, 2000]) {
            await wait(delay);

            if (isStale()) {
                return;
            }

            await refreshStatus();

            const settled = enabled
                ? status?.enabled && status.url?.includes(`:${port}/`)
                : !status?.enabled;

            if (settled) {
                return;
            }
        }
    }

    let appliedSettings = `${configuration.mcp_enabled} ${configuration.mcp_port}`;

    $effect(() => {
        const enabled = configuration.mcp_enabled;
        const port = configuration.mcp_port;
        const settings = `${enabled} ${port}`;

        if (!isLocal || settings === appliedSettings) {
            return;
        }

        appliedSettings = settings;
        let stale = false;
        untrack(() => refreshUntilSettled(enabled, port, () => stale));

        return () => { stale = true; };
    });

    function onPortChange(event: Event) {
        const port = Number((event.target as HTMLInputElement).value);
        portError = !Number.isInteger(port) || port < 1024 || port > 65535;

        if (!portError) {
            configuration.mcp_port = port;
        }
    }

    async function createToken(event: SubmitEvent) {
        event.preventDefault();

        if (!name.trim()) {
            toast.error("Token name cannot be empty");
            return;
        }

        creating = true;

        try {
            const result = await mcpApi!.createToken(name.trim(), access);
            tokens = [...(tokens ?? []), result.token];
            name = "";

            if (!isRawToken(result.raw_token)) {
                created = null;
                toast.error("The server sent a token that is not valid", { description: "It can't be used, so revoke it." });
                return;
            }

            created = { id: result.token.id, raw: result.raw_token };
        }
        catch (e) {
            toast.error("Failed to create token");
            console.error("Failed to create token", e);
        }
        finally {
            creating = false;
        }
    }

    async function revokeToken(token: McpToken) {
        try {
            await mcpApi!.deleteToken(token);
            revoked.add(token.id);
            tokens = (tokens ?? []).filter(x => x.id !== token.id);

            if (created?.id === token.id) {
                created = null;
            }
        }
        catch (e) {
            toast.error("Failed to revoke token");
            console.error("Failed to revoke token", e);
        }
    }

    async function copy(text: string, what: string) {
        try {
            await navigator.clipboard.writeText(text);
            toast.success(`${what} copied to clipboard`);
        }
        catch (e) {
            toast.error(`Failed to copy ${what.toLowerCase()} to clipboard`);
            console.error(`Failed to copy ${what.toLowerCase()} to clipboard`, e);
        }
    }

    onMount(async () => {
        if (!mcpApi) {
            return;
        }

        const initial = await refreshStatus();

        if (!initial || (!isLocal && !initial.enabled)) {
            return;
        }

        try {
            const loaded = await mcpApi.getTokens();
            // Keep what was created or revoked while the list was loading
            const added = (tokens ?? []).filter(x => !loaded.some(y => y.id === x.id));
            tokens = [...loaded, ...added].filter(x => !revoked.has(x.id));
        }
        catch (e) {
            loadError = true;
            toast.error("Failed to load tokens");
            console.error("Failed to load tokens", e);
        }
    });
</script>

{#if status}
<Card>
    <CardHeader>
        <CardTitle>AI access (MCP)</CardTitle>
    </CardHeader>
    <CardContent class="text-sm flex flex-col gap-5">
        {#if isLocal}
            <div class="flex flex-row flex-wrap items-center justify-between gap-3">
                <CheckboxWithLabel bind:value={configuration.mcp_enabled} label="Allow AI assistants to connect" />
                <div class="flex flex-row items-center gap-2">
                    <Label for="mcp_port">Port</Label>
                    <Input
                        id="mcp_port"
                        type="number"
                        min="1024"
                        max="65535"
                        class="w-28"
                        aria-invalid={portError}
                        aria-describedby={portError ? "mcp_port_error" : undefined}
                        value={configuration.mcp_port}
                        onchange={onPortChange} />
                </div>
            </div>
            {#if portError}
                <p id="mcp_port_error" class="text-destructive">Port must be a number between 1024 and 65535.</p>
            {/if}
        {/if}

        {#if status.error}
            <p class="text-destructive break-words" role="status">{status.error}</p>
        {:else if isLocal}
            <p class="break-all" role="status">
                {#if status.enabled}
                    <span class="text-green-500" aria-hidden="true">●</span> Running at {url}
                {:else}
                    <span class="text-muted-foreground" aria-hidden="true">●</span> Not running
                {/if}
            </p>
        {/if}

        {#if !isLocal && !status.enabled}
            <p>AI access is disabled on this server.</p>
        {:else}
            <form class="flex flex-row flex-wrap items-end gap-2" onsubmit={createToken}>
                <div class="flex flex-col space-y-1.5 grow basis-24">
                    <Label for="mcp_token_name">Name</Label>
                    <Input id="mcp_token_name" placeholder="laptop" bind:value={name} />
                </div>
                <div class="flex flex-col space-y-1.5">
                    <Label for="mcp_token_access">Access</Label>
                    <Select.Root type="single" bind:value={access}>
                        <Select.Trigger id="mcp_token_access" class="w-44">{accessNames[access]}</Select.Trigger>
                        <Select.Content>
                            {#each Object.entries(accessNames) as [key, value]}
                                <Select.Item value={key}>{value}</Select.Item>
                            {/each}
                        </Select.Content>
                    </Select.Root>
                </div>
                <Button type="submit" disabled={creating}>Create token</Button>
            </form>

            {#if created}
                <div class="flex flex-col gap-2 p-4 border rounded-md">
                    <p class="font-medium">Copy this now, it won't be shown again:</p>
                    <p>For Claude Code, run this command:</p>
                    <code class="break-all select-all">{command}</code>
                    <Button class="self-start" onclick={() => copy(command, "Command")}>Copy command</Button>
                    <details>
                        <summary class="cursor-pointer">For Claude Desktop</summary>
                        <div class="flex flex-col items-start gap-2 pt-2">
                            <p>
                                Install <a class="underline" href="https://nodejs.org" target="_blank" rel="noreferrer">Node.js</a>.
                                In the developer settings of Claude Desktop, click Edit Config to find claude_desktop_config.json.
                                Add this to the file, then quit Claude Desktop completely and start it again.
                                If the file already has "mcpServers", add only the "mesh-organiser" part to it.
                            </p>
                            <pre class="w-full whitespace-pre-wrap break-all select-all font-mono">{desktopConfig}</pre>
                            <Button variant="outline" onclick={() => copy(desktopConfig, "Configuration")}>Copy configuration</Button>
                        </div>
                    </details>
                    <Button class="self-start" variant="outline" onclick={() => created = null}>Dismiss</Button>
                </div>
            {/if}

            {#if loadError}
                <p class="text-destructive">Could not load tokens.</p>
            {/if}

            {#if tokens && tokens.length > 0}
                <div class="flex flex-col gap-2">
                    {#each tokens as token (token.id)}
                        <Separator />
                        <div class="flex flex-row items-center gap-2 mr-1">
                            <p class="grow min-w-0 break-words">
                                {token.name} · {accessNames[token.access]} · {token.last_used ? `last used ${timeSinceDate(new Date(token.last_used))}` : "never used"}
                            </p>
                            <Popover.Root>
                                <Popover.Trigger class={buttonVariants({ "variant": "ghost", "size": "mi"})} aria-label="Revoke token '{token.name}'" title="Revoke">
                                    <Trash />
                                </Popover.Trigger>
                                <Popover.Content class="w-80 flex flex-col gap-10">
                                    <h1 class="text-center font-bold">Are you sure?</h1>
                                    <Button variant="destructive" onclick={() => revokeToken(token)}>Revoke token '{token.name}'</Button>
                                </Popover.Content>
                            </Popover.Root>
                        </div>
                    {/each}
                </div>
            {:else if tokens && !loadError}
                <p class="text-muted-foreground">No tokens yet.</p>
            {/if}
        {/if}
    </CardContent>
</Card>
{/if}
