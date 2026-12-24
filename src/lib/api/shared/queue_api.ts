import { toast } from "svelte-sonner";
import { countWriter } from "$lib/utils";
import { updateSidebarState } from "$lib/sidebar_data.svelte";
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

export interface QueueCounts {
    waiting: number;
    printing: number;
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
    getQueueCounts() : Promise<QueueCounts>;
    addToQueue(items : NewQueueItem[], place : QueuePlace) : Promise<void>;
    updateQueueItem(id : number, update : QueueItemUpdate) : Promise<void>;
    moveQueueItem(id : number, place : QueuePlace) : Promise<void>;
    removeFromQueue(ids : number[]) : Promise<void>;
    clearFinishedQueue() : Promise<void>;
}

// Sent after models were added from a menu or a panel, so that an open queue page can load its list again
export const QUEUE_CHANGED_EVENT = "print-queue-changed";

export async function addModelsToQueue(models : Model[], queueApi : IQueueApi) : Promise<void> {
    const items = models.map(model => ({ modelId: model.id, quantity: 1, notes: null }));
    await queueApi.addToQueue(items, "Back");
    toast.success(`Added ${countWriter("model", items)} to the print queue`);
    window.dispatchEvent(new Event(QUEUE_CHANGED_EVENT));
    await updateSidebarState();
}
