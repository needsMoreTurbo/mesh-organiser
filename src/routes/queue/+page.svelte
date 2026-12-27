<script lang="ts">
    import { getContainer } from "$lib/api/dependency_injection";
    import { IMcpApi } from "$lib/api/shared/mcp_api";
    import { defaultModelFilter, IModelApi, type Model } from "$lib/api/shared/model_api";
    import { IQueueApi, QUEUE_CHANGED_EVENT, type QueueItem, type QueueItemUpdate, type QueueStatus } from "$lib/api/shared/queue_api";
    import { ILocalApi } from "$lib/api/shared/local_api";
    import { ISlicerApi } from "$lib/api/shared/slicer_api";
    import ModelEdit from "$lib/components/edit/model.svelte";
    import { Button } from "$lib/components/ui/button/index.js";
    import { Checkbox } from "$lib/components/ui/checkbox/index.js";
    import QueueItemRow, { type QueueField } from "$lib/components/view/queue-item.svelte";
    import Spinner from "$lib/components/view/spinner.svelte";
    import { configurationMeta, currentUser } from "$lib/configuration.svelte";
    import { IsMobile } from "$lib/hooks/is-mobile.svelte";
    import { sidebarState, updateSidebarState } from "$lib/sidebar_data.svelte";
    import FolderOpen from "@lucide/svelte/icons/folder-open";
    import Slice from "@lucide/svelte/icons/slice";
    import Undo2 from "@lucide/svelte/icons/undo-2";
    import { listen } from "@tauri-apps/api/event";
    import { onMount, tick } from "svelte";
    import { toast } from "svelte-sonner";
    import { SvelteMap, SvelteSet } from "svelte/reactivity";

    const queueApi = getContainer().optional<IQueueApi>(IQueueApi);
    const modelApi = getContainer().require<IModelApi>(IModelApi);
    const mcpApi = getContainer().optional<IMcpApi>(IMcpApi);
    const slicerApi = getContainer().optional<ISlicerApi>(ISlicerApi);
    const localApi = getContainer().optional<ILocalApi>(ILocalApi);
    const isMobile = new IsMobile();
    const readOnly = $derived(configurationMeta.applicationReadOnly);

    let items = $state.raw<QueueItem[]>([]);
    let models = $state.raw(new Map<number, Model>());
    let loaded = $state(false);
    let loadFailed = $state(false);

    // The model in the side panel, which edits it
    let selected = $state<Model|null>(null);
    // Every model that has been in the panel, with the same model as the server last sent it.
    // A closed one can still have a save waiting, so it is kept up to date too
    const opened = new Map<number, { model: Model, onServer: Model }>();

    // Text in the fields lives here, so that loading the list again doesn't overwrite it
    const drafts = new SvelteMap<string, { text: string, saved: boolean }>();
    const busy = new SvelteSet<number>();
    let clearing = $state(false);

    const printing = $derived(items.filter(x => x.status === "Printing"));
    const waiting = $derived(items.filter(x => x.status === "Waiting"));
    const finished = $derived(items.filter(x => x.status === "Done"));

    // Ids of the ticked items, to open them together
    const ticked = new SvelteSet<number>();
    const tickedItems = $derived(items.filter(x => ticked.has(x.id) && models.has(x.modelId)));
    // A model can be in the queue more than once, but only has to be opened once
    const tickedModels = $derived([...new Set(tickedItems.map(x => x.modelId))].map(id => models.get(id)!));
    let opening = $state(false);

    let list = $state<HTMLElement>();
    let destroyed = false;
    let outdated = false;
    let loading: Promise<void>|null = null;
    let applying = false;

    // Only one request runs at a time. An answer that is outdated by the time it arrives is dropped
    function reload() : Promise<void> {
        outdated = true;
        loading ??= load();
        return loading;
    }

    async function load() {
        try {
            while (outdated && !destroyed) {
                outdated = false;
                const newItems = await queueApi!.getQueue(true);
                const newModels = await loadModels(newItems);

                if (!outdated && !destroyed) {
                    await apply(newItems, newModels);
                }
            }
        }
        catch (error) {
            loadFailed = !loaded;
            throw error;
        }
        finally {
            loading = null;
        }
    }

    async function loadModels(queueItems: QueueItem[]) : Promise<Map<number, Model>> {
        const ids = [...new Set(queueItems.map(x => x.modelId))];
        const result = new Map<number, Model>();

        for (let i = 0; i < ids.length; i += 100) {
            const filter = { ...defaultModelFilter(), modelIds: ids.slice(i, i + 100) };

            for (const model of await modelApi.getModels(filter, 1, 100)) {
                result.set(model.id, model);
            }
        }

        return result;
    }

    async function apply(newItems: QueueItem[], newModels: Map<number, Model>) {
        const active = document.activeElement as HTMLTextAreaElement|null;
        const field = active?.dataset.field;
        const selection = field ? [active!.selectionStart, active!.selectionEnd] as const : null;

        // A field that is moved in the list loses focus, which must not count as the user leaving it
        applying = true;
        items = newItems;
        models = newModels;
        loaded = true;
        loadFailed = false;
        sidebarState.queue = newItems.filter(x => x.status !== "Done");
        updateOpened(newModels);

        for (const id of [...ticked]) {
            if (!newItems.some(x => x.id === id)) {
                ticked.delete(id);
            }
        }

        await tick();

        if (field && document.activeElement !== active) {
            const element = list?.querySelector<HTMLTextAreaElement>(`[data-field="${field}"]`);
            element?.focus({ preventScroll: true });
            element?.setSelectionRange(selection![0], selection![1]);
        }

        applying = false;

        for (const key of [...drafts.keys()]) {
            const [id, name] = key.split(":");
            const item = newItems.find(x => x.id === Number(id));

            if (!item) {
                drafts.delete(key);
            }
            else if (item.status === "Done") {
                // It was finished elsewhere and has no fields anymore
                commit(item.id, name as QueueField);
            }
        }
    }

    // Labels and groups can hold the same things in another order, or with other fields
    function comparable(key: keyof Model, model: Model) : string {
        if (key === "labels") {
            return JSON.stringify(model.labels.map(x => [x.id, x.name, x.color]).sort((a, b) => Number(a[0]) - Number(b[0])));
        }

        if (key === "group") {
            return JSON.stringify(model.group ? [model.group.id, model.group.name] : null);
        }

        return JSON.stringify(model[key]);
    }

    // Brings changes made on the server into the panel. Otherwise its next save would undo them.
    // Fields that were changed in the panel are left alone
    function mergeFromServer(model: Model, old: Model, fresh: Model) {
        for (const key of Object.keys(fresh) as (keyof Model)[]) {
            if (key !== "flags" && comparable(key, fresh) !== comparable(key, old) && comparable(key, model) === comparable(key, old)) {
                (model as any)[key] = fresh[key];
            }
        }

        for (const flag of ["printed", "favorite"] as const) {
            if (fresh.flags[flag] !== old.flags[flag] && model.flags[flag] === old.flags[flag]) {
                model.flags[flag] = fresh.flags[flag];
            }
        }
    }

    function updateOpened(newModels: Map<number, Model>) {
        for (const [id, entry] of opened) {
            const fresh = newModels.get(id);

            if (fresh) {
                mergeFromServer(entry.model, entry.onServer, fresh);
                entry.onServer = fresh;
            }
            else {
                // Deleted, or no longer in the queue
                opened.delete(id);

                if (selected?.id === id) {
                    selected = null;
                }
            }
        }
    }

    function open(modelId: number) {
        let entry = opened.get(modelId);
        const fresh = models.get(modelId);

        if (!entry && fresh) {
            const model = $state(fresh);
            entry = { model, onServer: fresh };
            opened.set(modelId, entry);
        }

        selected = entry?.model ?? null;
    }

    function close() {
        selected = null;
    }

    // Changes to one item run one after the other. Errors go to the global error handler
    const pending = new Map<number, Promise<void>>();

    function enqueue(id: number, job: () => Promise<void>) : Promise<void> {
        const next: Promise<void> = (pending.get(id) ?? Promise.resolve())
            .then(job)
            .catch(error => { Promise.reject(error); })
            .finally(() => {
                if (pending.get(id) === next) {
                    pending.delete(id);
                }
            });

        pending.set(id, next);
        return next;
    }

    // Runs a change and loads the list again. When both fail, the error of the change is the one shown
    async function thenReload(action: () => Promise<void>, load: () => Promise<void>) {
        try {
            await action();
        }
        catch (error) {
            await load().catch(() => {});
            throw error;
        }

        await load();
    }

    function change(action: () => Promise<void>) {
        return thenReload(action, async () => {
            await reload();
            await updateSidebarState();
        });
    }

    async function act(id: number, action: () => Promise<void>) {
        if (busy.has(id)) {
            return;
        }

        busy.add(id);
        await enqueue(id, () => change(action));
        busy.delete(id);
    }

    function isFocused(key: string) : boolean {
        return (document.activeElement as HTMLElement|null)?.dataset.field === key;
    }

    function commit(id: number, field: QueueField) {
        const key = `${id}:${field}`;
        const draft = drafts.get(key);
        const item = items.find(x => x.id === id);

        if (applying || !draft || !item) {
            return;
        }

        const forget = () => {
            if (drafts.get(key)?.saved && !isFocused(key)) {
                drafts.delete(key);
            }
        };

        if (draft.saved) {
            // A save that is still running needs the text until the list has been loaded again
            if (!pending.has(id)) {
                forget();
            }

            return;
        }

        const text = draft.text.trim();
        let update: QueueItemUpdate;
        let unchanged: boolean;

        if (field === "quantity") {
            if (!/^\d+$/.test(text)) {
                drafts.delete(key);
                toast.error("Quantity must be a whole number from 1 to 999");
                return;
            }

            update = { quantity: Number(text) };
            unchanged = Number(text) === item.quantity;
        }
        else {
            update = { notes: text || null };
            unchanged = text === (item.notes ?? "");
        }

        const sent = { text: draft.text, saved: true };
        drafts.set(key, sent);

        if (unchanged && !pending.has(id)) {
            forget();
            return;
        }

        enqueue(id, async () => {
            const save = async () => {
                try {
                    await queueApi!.updateQueueItem(id, update);
                }
                catch (error) {
                    if (drafts.get(key) === sent) {
                        const type = (error as { error_type?: string }|null)?.error_type;

                        if (type === "InvalidRequest" || type === "NotFound") {
                            // Goes back to the saved value
                            drafts.delete(key);
                        }
                        else {
                            // For example a lost connection. The text stays, and is sent again when the field is left
                            drafts.set(key, { text: sent.text, saved: false });
                        }
                    }

                    throw error;
                }
            };

            try {
                await thenReload(save, reload);
            }
            finally {
                forget();
            }
        });
    }

    function setStatus(item: QueueItem, status: QueueStatus) {
        act(item.id, async () => {
            // Finishing marks the model as printed. A save from the panel must not undo that,
            // also when it runs before the list has been loaded again
            const model = status === "Done" ? opened.get(item.modelId)?.model : undefined;
            const marked = model && !model.flags.printed;

            if (marked) {
                model.flags.printed = true;
            }

            try {
                await queueApi!.updateQueueItem(item.id, { status });
            }
            catch (error) {
                if (marked) {
                    model.flags.printed = false;
                }

                throw error;
            }
        });
    }

    function setTicked(changed: QueueItem[], value: boolean) {
        for (const item of changed) {
            if (value) {
                ticked.add(item.id);
            }
            else {
                ticked.delete(item.id);
            }
        }
    }

    async function openTicked(action: (models: Model[]) => Promise<void>) {
        opening = true;

        try {
            await action(tickedModels);
        }
        finally {
            opening = false;
        }
    }

    async function clearFinished() {
        clearing = true;

        try {
            await change(() => queueApi!.clearFinishedQueue());
        }
        finally {
            clearing = false;
        }
    }

    function onDeleteModel() {
        selected = null;
        reload();
    }

    onMount(() => {
        if (!queueApi) {
            return;
        }

        const onOutdated = () => { reload(); };
        window.addEventListener("focus", onOutdated);
        window.addEventListener(QUEUE_CHANGED_EVENT, onOutdated);

        // Sent when an AI assistant changes the local library
        const unlisten = mcpApi?.hasLocalListener
            ? listen<number>("library-changed", (event) => {
                if (event.payload === currentUser.id) {
                    reload();
                }
            })
            : null;

        reload();

        return () => {
            // Saves what was typed, in case the field didn't lose focus before the page was left
            for (const key of [...drafts.keys()]) {
                const [id, field] = key.split(":");
                commit(Number(id), field as QueueField);
            }

            destroyed = true;
            window.removeEventListener("focus", onOutdated);
            window.removeEventListener(QUEUE_CHANGED_EVENT, onOutdated);
            unlisten?.then(stop => stop());
        };
    });
</script>

<div class="flex flex-row h-full">
    {#if !isMobile.current || !selected}
        <div class="flex flex-col gap-1 flex-1" style="min-width: 0;">
            <div class="flex flex-row flex-wrap items-center gap-x-3 gap-y-2 px-5 py-3 {isMobile.current ? "pl-12" : ""}">
                <h1 class="text-2xl font-semibold leading-10 mr-auto">Print Queue</h1>
                {#if items.length > 0}
                    {#if tickedItems.length > 0}
                        <span class="text-sm text-muted-foreground">{tickedItems.length} selected</span>
                    {/if}
                    {#if slicerApi}
                        <Button disabled={opening || tickedItems.length <= 0} onclick={() => openTicked(x => slicerApi.openInSlicer(x))}><Slice /> Open in slicer</Button>
                    {/if}
                    {#if localApi}
                        <Button disabled={opening || tickedItems.length <= 0} onclick={() => openTicked(x => localApi.openInFolder(x, false))}><FolderOpen /> Open in folder</Button>
                    {/if}
                {/if}
                {#if finished.length > 0 && !readOnly}
                    <Button variant="secondary" disabled={clearing} onclick={clearFinished}>Clear finished</Button>
                {/if}
            </div>

            <div class="overflow-y-auto h-full flex flex-col gap-6 px-5 pb-3" bind:this={list}>
                {#if !queueApi || loadFailed}
                    <div class="flex justify-center items-center p-8 rounded-md border border-dashed">
                        <span>The print queue isn't available</span>
                    </div>
                {:else if !loaded}
                    <div class="flex justify-center p-8">
                        <Spinner />
                    </div>
                {:else if items.length <= 0}
                    <div class="flex flex-col justify-center items-center gap-2 p-8 rounded-md border border-dashed text-center">
                        <span class="text-xl">Nothing to print yet</span>
                        {#if !readOnly}
                            <span class="text-sm text-muted-foreground">Right-click a model and choose "Add to print queue", or use the button above the model's preview.</span>
                        {/if}
                    </div>
                {:else}
                    {@render Section("Printing", printing, true)}
                    {@render Section("Waiting", waiting, true)}
                    {@render Section("Finished (latest 50)", finished, false)}
                {/if}
            </div>
        </div>
    {/if}

    {#if selected}
        <div class="{isMobile.current ? "w-full" : "w-[400px] min-w-[400px]"} relative mx-4 my-2 overflow-y-auto hide-scrollbar flex flex-col gap-4">
            <Button variant={isMobile.current ? "default" : "secondary"} class="shrink-0" onclick={close}>
                <Undo2 /> Close model preview
            </Button>
            {#key selected.id}
                <ModelEdit model={selected} onDelete={onDeleteModel} />
            {/key}
        </div>
    {/if}
</div>

{#snippet Section(title: string, sectionItems: QueueItem[], selectAll: boolean)}
    {#if sectionItems.length > 0}
        <section class="flex flex-col gap-2">
            <div class="flex flex-row items-center gap-4 text-sm text-muted-foreground">
                <h2 class="font-semibold uppercase">{title}</h2>
                {#if selectAll}
                    {@const available = sectionItems.filter(x => models.has(x.modelId))}
                    {@const count = available.filter(x => ticked.has(x.id)).length}
                    <label class="flex flex-row items-center gap-2 cursor-pointer">
                        <Checkbox
                            aria-label="Select all: {title}"
                            disabled={available.length <= 0}
                            bind:checked={() => count > 0 && count === available.length, (value) => setTicked(available, value)}
                            bind:indeterminate={() => count > 0 && count < available.length, () => {}}
                        />
                        Select all
                    </label>
                {/if}
            </div>
            {#each sectionItems as item, index (item.id)}
                <QueueItemRow
                    {item}
                    {readOnly}
                    model={selected?.id === item.modelId ? selected : models.get(item.modelId)}
                    selected={selected?.id === item.modelId}
                    ticked={ticked.has(item.id)}
                    onTick={(value) => setTicked([item], value)}
                    busy={busy.has(item.id)}
                    quantityDraft={drafts.get(`${item.id}:quantity`)?.text}
                    notesDraft={drafts.get(`${item.id}:notes`)?.text}
                    top={index > 0 ? "Front" : null}
                    up={index > 0 ? { Before: sectionItems[index - 1].id } : null}
                    down={index >= sectionItems.length - 1 ? null : index + 2 < sectionItems.length ? { Before: sectionItems[index + 2].id } : "Back"}
                    onOpen={() => open(item.modelId)}
                    onInput={(field, text) => drafts.set(`${item.id}:${field}`, { text, saved: false })}
                    onCommit={(field) => commit(item.id, field)}
                    onCancel={(field) => drafts.delete(`${item.id}:${field}`)}
                    onStatus={(status) => setStatus(item, status)}
                    onMove={(place) => act(item.id, () => queueApi!.moveQueueItem(item.id, place))}
                    onQueueAgain={() => act(item.id, () => queueApi!.addToQueue([{ modelId: item.modelId, quantity: item.quantity, notes: item.notes }], "Back"))}
                    onRemove={() => act(item.id, () => queueApi!.removeFromQueue([item.id]))}
                />
            {/each}
        </section>
    {/if}
{/snippet}
