<script lang="ts">
    import type { Model } from "$lib/api/shared/model_api";
    import type { QueueItem, QueuePlace, QueueStatus } from "$lib/api/shared/queue_api";
    import { Button } from "$lib/components/ui/button/index.js";
    import { Checkbox } from "$lib/components/ui/checkbox/index.js";
    import { Input } from "$lib/components/ui/input";
    import { Textarea } from "$lib/components/ui/textarea/index.js";
    import ModelImg from "$lib/components/view/model-img.svelte";
    import ArrowUpToLine from "@lucide/svelte/icons/arrow-up-to-line";
    import ChevronDown from "@lucide/svelte/icons/chevron-down";
    import ChevronUp from "@lucide/svelte/icons/chevron-up";
    import Trash2 from "@lucide/svelte/icons/trash-2";

    export type QueueField = "quantity" | "notes";

    interface Props {
        item: QueueItem;
        model: Model|undefined;
        readOnly: boolean;
        busy: boolean;
        selected: boolean;
        ticked: boolean;
        // Text that has been typed, but may not have been saved yet
        quantityDraft: string|undefined;
        notesDraft: string|undefined;
        // Where a waiting item can move to. Null when it can't go that way
        top?: QueuePlace|null;
        up?: QueuePlace|null;
        down?: QueuePlace|null;
        onOpen: () => void;
        onTick: (ticked: boolean) => void;
        onInput: (field: QueueField, text: string) => void;
        onCommit: (field: QueueField) => void;
        onCancel: (field: QueueField) => void;
        onStatus: (status: QueueStatus) => void;
        onMove: (place: QueuePlace) => void;
        onQueueAgain: () => void;
        onRemove: () => void;
    }

    const props: Props = $props();

    const name = $derived(props.model?.name ?? "Unknown model");
    const quantity = $derived(props.quantityDraft ?? String(props.item.quantity));
    const notes = $derived(props.notesDraft ?? props.item.notes ?? "");
    const finished = $derived(props.item.status === "Done");

    function onKeyDown(event: KeyboardEvent, field: QueueField) {
        // Shift and enter adds a line to the notes
        if (event.key === "Enter" && !event.shiftKey && !event.isComposing) {
            event.preventDefault();
            props.onCommit(field);
        }
        else if (event.key === "Escape") {
            props.onCancel(field);
        }
    }
</script>

<div data-queue-item={props.item.id} class="flex flex-row flex-wrap items-center gap-x-3 gap-y-2 border rounded-lg p-2 px-3 {props.selected ? "border-primary" : ""}">
    <Checkbox aria-label="Select {name}" disabled={!props.model} bind:checked={() => props.ticked, (ticked) => props.onTick(ticked)} />
    <button type="button" class="shrink-0" aria-label="Open {name}" disabled={!props.model} onclick={props.onOpen}>
        {#if props.model}
            <ModelImg model={props.model} class="h-14 w-14 overflow-hidden [&_img]:h-full [&_img]:w-full [&_img]:object-contain" />
        {:else}
            <div class="h-14 w-14"></div>
        {/if}
    </button>

    <div class="flex flex-col gap-1 flex-1 min-w-[12rem]">
        <button type="button" class="font-bold truncate text-left hover:underline" disabled={!props.model} onclick={props.onOpen}>{name}</button>

        {#if finished || props.readOnly}
            <div class="flex flex-row gap-3 text-sm">
                <span>x{props.item.quantity}</span>
                {#if props.item.finished}
                    <span class="text-muted-foreground whitespace-nowrap">{props.item.finished.toLocaleDateString(undefined, { day: "numeric", month: "short" })}</span>
                {/if}
                {#if props.item.notes}
                    <span class="truncate text-muted-foreground" title={props.item.notes}>{props.item.notes}</span>
                {/if}
            </div>
        {:else}
            <div class="flex flex-row items-start gap-2">
                <span class="text-sm leading-9" aria-hidden="true">x</span>
                <Input
                    class="h-9 w-16 shrink-0"
                    inputmode="numeric"
                    maxlength={4}
                    aria-label="Quantity of {name}"
                    data-field="{props.item.id}:quantity"
                    value={quantity}
                    oninput={(e: Event) => props.onInput("quantity", (e.target as HTMLInputElement).value)}
                    onblur={() => props.onCommit("quantity")}
                    onkeydown={(e: KeyboardEvent) => onKeyDown(e, "quantity")}
                />
                <Textarea
                    class="h-auto min-h-9 resize-none py-1.5"
                    rows={Math.min(notes.split("\n").length, 4)}
                    maxlength={1000}
                    placeholder="Notes"
                    aria-label="Notes for {name}"
                    data-field="{props.item.id}:notes"
                    value={notes}
                    oninput={(e: Event) => props.onInput("notes", (e.target as HTMLTextAreaElement).value)}
                    onblur={() => props.onCommit("notes")}
                    onkeydown={(e: KeyboardEvent) => onKeyDown(e, "notes")}
                />
            </div>
        {/if}
    </div>

    {#if !props.readOnly}
        <div class="flex flex-row flex-wrap items-center justify-end gap-1 ml-auto">
            {#if props.item.status === "Waiting"}
                {@render MoveButton(props.top, "Move to top", `Move ${name} to the top`, ArrowUpToLine)}
                {@render MoveButton(props.up, "Move up", `Move ${name} up`, ChevronUp)}
                {@render MoveButton(props.down, "Move down", `Move ${name} down`, ChevronDown)}
                <Button size="sm" variant="secondary" disabled={props.busy} aria-label="Start: {name}" onclick={() => props.onStatus("Printing")}>Start</Button>
                <Button size="sm" disabled={props.busy} aria-label="Done: {name}" onclick={() => props.onStatus("Done")}>Done</Button>
            {:else if props.item.status === "Printing"}
                <Button size="sm" disabled={props.busy} aria-label="Done: {name}" onclick={() => props.onStatus("Done")}>Done</Button>
                <Button size="sm" variant="secondary" disabled={props.busy} aria-label="Back to waiting: {name}" onclick={() => props.onStatus("Waiting")}>Back to waiting</Button>
            {:else}
                <Button size="sm" variant="secondary" disabled={props.busy} aria-label="Queue again: {name}" onclick={props.onQueueAgain}>Queue again</Button>
            {/if}
            <Button size="icon" variant="ghost" class="h-9 w-9" title="Remove" aria-label="Remove {name} from the queue" disabled={props.busy} onclick={props.onRemove}>
                <Trash2 />
            </Button>
        </div>
    {/if}
</div>

{#snippet MoveButton(place: QueuePlace|null|undefined, title: string, label: string, Icon: typeof ChevronUp)}
    <Button size="icon" variant="ghost" class="h-9 w-9" {title} aria-label={label} disabled={props.busy || !place} onclick={() => place && props.onMove(place)}>
        <Icon />
    </Button>
{/snippet}
