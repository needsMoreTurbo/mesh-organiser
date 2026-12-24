<script lang="ts">
    import "../app.css";
    import * as Sidebar from "$lib/components/ui/sidebar/index.js";
    import AppSidebar from "$lib/components/app-sidebar.svelte";
    import { ModeWatcher } from "mode-watcher";
    import { onMount } from "svelte";
    import { listen } from '@tauri-apps/api/event';
    import { Toaster } from "$lib/components/ui/sonner/index.js";
    import { toast } from "svelte-sonner";
    import { afterNavigate, beforeNavigate, goto } from '$app/navigation';
    import { page } from '$app/state';
    import { getCurrentWindow } from '@tauri-apps/api/window';
    import { check, type Update } from '@tauri-apps/plugin-updater';
    import { relaunch } from '@tauri-apps/plugin-process';
    import { confirm } from '@tauri-apps/plugin-dialog';
    import { IsMobile } from "$lib/hooks/is-mobile.svelte";
    import { getCurrentWebview } from "@tauri-apps/api/webview";
    import { debounce, wait } from "$lib/utils";
    import { setTheme } from "$lib/theme";
    import UpdatePopup from "$lib/components/view/tauri-update-popup.svelte";
    import DragSelectedModelsRoot from "$lib/components/view/drag-selected-models-root.svelte";
    import { initApi } from "$lib/api/api";
    import { configuration, configurationMeta, currentUser, panicState, updateConfiguration } from "$lib/configuration.svelte";
    import { updateSidebarState } from "$lib/sidebar_data.svelte";
    import { updateState } from "$lib/update_data.svelte";
    import Spinner from "$lib/components/view/spinner.svelte";
    import { type Configuration } from "$lib/api/shared/settings_api";
    import { getContainer } from "$lib/api/dependency_injection";
    import { ISidebarStateApi } from "$lib/api/shared/sidebar_state_api";
    import { IUserApi } from "$lib/api/shared/user_api";
    import { IMcpApi } from "$lib/api/shared/mcp_api";
    import { accountLinkData } from "$lib/account_link_data.svelte";
    import WebAccountLinkPopup from "$lib/components/view/web-account-link-popup.svelte";

    let { children } = $props();
    let initializationDone = $state(false);
    let hasSidebar = $state(true);

    interface Error
    {
        error_inner_message: string,
        error_message: string,
        error_type: string
    }

    onMount(async () => {
        initializationDone = false;
        window.onerror = function (message, source, lineno, colno, error) {
            toast.error(`Error: ${message}`);
        };

        addEventListener("unhandledrejection", (event) => {
            let reason : Error = event.reason;
            if (reason.error_message && reason.error_inner_message)
            {
                toast.error(reason.error_message, {
                    description: reason.error_inner_message
                });
            }
            else {
                toast.error("An unknown error occurred.", {
                    description: (reason as any).message
                });
            }

        });

        await initApi();
        configurationMeta.configurationLoaded = true;
        await setTheme(configuration.theme);

        let userApi = getContainer().optional<IUserApi>(IUserApi);

        if (userApi) {
            if (!await userApi.isAuthenticated()) {
                await goto("/login");
            }
        }

        if (panicState.inPanic) {
            await goto("/panic");
        }

        if (getContainer().optional<ISidebarStateApi>(ISidebarStateApi) == null) {
            hasSidebar = false;
        }
        else {
            await updateSidebarState();
        }

        initializationDone = true;
    });

    const is_mobile = new IsMobile();

    const onSaveConfiguration = debounce(
        async (edited_configuration: Configuration) => {
            console.log("Setting config", edited_configuration);
            await updateConfiguration(edited_configuration);
        },
        400,
    );

    $effect(() => {
        if (!initializationDone)
            return;

        const modified_configuration = $state.snapshot(configuration);

        if (!configurationMeta.configurationLoaded) {
            return;
        }
        
        onSaveConfiguration(modified_configuration);
    });

    let pageVersion = $state(0);
    let sidebarOutdated = false;
    let libraryToast: string | number | undefined;
    // How often going to another page loaded data again
    let pageLoads = 0;

    function refreshSidebar() {
        sidebarOutdated = false;
        return updateSidebarState();
    }

    // Recreates the current page, which then loads its data again
    async function refreshPage() {
        libraryToast = undefined;
        const loads = pageLoads;

        // Forms save up to a second after the last edit. Loading before that would bring back the old values
        await wait(1200);

        if (pageLoads !== loads) {
            return;
        }

        await refreshSidebar();

        // The settings show no library data, but may hold a new access token that can't be shown again
        if (pageLoads === loads && !page.url.pathname.startsWith("/settings")) {
            pageVersion++;
        }
    }

    const onLibraryChanged = debounce(() => {
        // A label page is built from the labels in the sidebar, and would reset while the user is editing.
        // There this waits for the user to refresh or leave the page
        if (page.url.pathname.startsWith("/label/")) {
            sidebarOutdated = true;
        }
        else {
            refreshSidebar();
        }

        // The print queue reloads its own list
        if (page.url.pathname === "/queue") {
            return;
        }

        // Stays until the page is loaded again, because editing old data would undo what the assistant did.
        // Showing it again under the same id would close it: the toast library can't update one without a time limit
        libraryToast ??= toast.info("Library updated by an AI assistant", {
            duration: Number.POSITIVE_INFINITY,
            onDismiss: () => libraryToast = undefined,
            cancel: { label: "Dismiss", onClick: () => libraryToast = undefined },
            action: { label: "Refresh", onClick: refreshPage },
        });
    }, 1000);

    beforeNavigate(({ from, to }) => {
        // These don't load the page again: a link to the current page, and going from one group to another
        const keepsData = from?.url.pathname === to?.url.pathname
            || (from?.url.pathname.startsWith("/group/") && to?.url.pathname.startsWith("/group/"));

        if (keepsData) {
            return;
        }

        pageLoads++;

        if (libraryToast !== undefined) {
            toast.dismiss(libraryToast);
            libraryToast = undefined;
        }
    });

    afterNavigate(() => {
        if (sidebarOutdated) {
            refreshSidebar();
        }
    });

    $effect(() => {
        // Only the local library is changed through this app. With an online account it isn't the one on screen
        if (!initializationDone || !getContainer().optional<IMcpApi>(IMcpApi)?.hasLocalListener) {
            return;
        }

        const unlisten = listen<number>("library-changed", (event) => {
            if (event.payload === currentUser.id) {
                onLibraryChanged();
            }
        });

        return () => { unlisten.then(stop => stop()); };
    });
</script>

<ModeWatcher />
<Toaster />
{#if initializationDone}
<DragSelectedModelsRoot class="w-full h-full">
    <Sidebar.Provider class="w-full h-full">
        {#if hasSidebar}
            <AppSidebar />
        {/if}
        <main class="h-full flex-1 flex flex-row" style="min-width: 0;">
            {#if is_mobile.current && hasSidebar}
                <Sidebar.Trigger class="aspect-square absolute z-10 h-10 w-10 bg-background" />
            {/if}
            <div class="flex-1 pl-2" style="min-width: 0;">
                {#key pageVersion}
                    {@render children?.()}
                {/key}
            </div>
        </main>
        {#if updateState.update}
            <UpdatePopup update={updateState.update} onDismiss={() => updateState.update = null} />
        {/if}
        {#if accountLinkData.showLinkUi}
            <WebAccountLinkPopup data={accountLinkData} onDismiss={() => accountLinkData.showLinkUi = false} />
        {/if}
    </Sidebar.Provider>
</DragSelectedModelsRoot>
{:else}
    <div class="w-full h-full flex justify-center items-center">
        <Spinner />
    </div>
{/if}