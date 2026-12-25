import { toast } from "svelte-sonner";
import { countWriter } from "$lib/utils";
import { sidebarState, updateSidebarState } from "$lib/sidebar_data.svelte";
import type { Model } from "./model_api";

export type QueueStatus = "Waiting" | "Printing" | "Done";

export type QueuePlace = "Front" | "Back" | { Before: number };

export interface QueueItem {
    id: number;
    modelId: number;
    quantity: number;
    notes: string|null;
    status: QueueStatus;
    added: Date;
    finished: Date|null;
}

export interface NewQueueItem {
    modelId: number;
    quantity: number;
    notes: string|null;
}

// Fields that are left out are not changed. Notes are cleared with null
export interface QueueItemUpdate {
    quantity?: number;
    notes?: string|null;
    status?: QueueStatus;
}

export const IQueueApi = Symbol('IQueueApi');

export interface IQueueApi {
    getQueue(includeFinished : boolean) : Promise<QueueItem[]>;
    addToQueue(items : NewQueueItem[], place : QueuePlace) : Promise<void>;
    updateQueueItem(id : number, update : QueueItemUpdate) : Promise<void>;
    moveQueueItem(id : number, place : QueuePlace) : Promise<void>;
    removeFromQueue(ids : number[]) : Promise<void>;
    clearFinishedQueue() : Promise<void>;
}

// Sent after the queue was changed from a menu or a panel, so that an open queue page can load its list again
export const QUEUE_CHANGED_EVENT = "print-queue-changed";

export async function addModelsToQueue(models : Model[], queueApi : IQueueApi) : Promise<void> {
    const items = models.map(model => ({ modelId: model.id, quantity: 1, notes: null }));
    await queueApi.addToQueue(items, "Back");
    toast.success(`Added ${countWriter("model", items)} to the print queue`);
    window.dispatchEvent(new Event(QUEUE_CHANGED_EVENT));
    await updateSidebarState();
}

// Whether all of these models are waiting or printing
export function areQueued(models : Model[]) : boolean {
    const queued = new Set(sidebarState.queue?.map(item => item.modelId));
    return models.length > 0 && models.every(model => queued.has(model.id));
}

let changing = false;

// For the checkbox in the panels. Uses the list on the server, because the queue could have been changed elsewhere
export async function setQueued(models : Model[], queued : boolean, queueApi : IQueueApi) : Promise<void> {
    if (changing) {
        return;
    }

    changing = true;

    try {
        const ids = new Set(models.map(model => model.id));
        const items = (await queueApi.getQueue(false)).filter(item => ids.has(item.modelId));
        const queuedIds = new Set(items.map(item => item.modelId));

        if (queued) {
            const missing = models.filter(model => !queuedIds.has(model.id));

            if (missing.length > 0) {
                await addModelsToQueue(missing, queueApi);
            }
            else {
                await updateSidebarState();
            }

            return;
        }

        const reasons = [
            items.some(item => item.status === "Printing") && "a print in progress",
            items.some(item => item.quantity > 1) && "a quantity above 1",
            items.some(item => item.notes) && "notes",
            items.length > queuedIds.size && "several entries for one model",
        ].filter(reason => !!reason);

        if (reasons.length <= 0) {
            await removeItems(items, queueApi);
            return;
        }

        toast.warning(`Remove ${countWriter("model", [...queuedIds])} from the print queue?`, {
            id: "remove-from-queue",
            description: `This also removes ${reasons.join(", ")}.`,
            duration: 15000,
            action: { label: "Remove", onClick: () => removeItems(items, queueApi) },
            cancel: { label: "Keep", onClick: () => {} },
        });
    }
    finally {
        changing = false;
    }
}

async function removeItems(items : QueueItem[], queueApi : IQueueApi) : Promise<void> {
    // Some can be finished or removed by now, and removing is all or nothing
    const current = new Set((await queueApi.getQueue(false)).map(item => item.id));
    const ids = items.map(item => item.id).filter(id => current.has(id));

    if (ids.length > 0) {
        await queueApi.removeFromQueue(ids);
        toast.success(`Removed ${countWriter("model", [...new Set(items.map(item => item.modelId))])} from the print queue`);
    }

    window.dispatchEvent(new Event(QUEUE_CHANGED_EVENT));
    await updateSidebarState();
}
