import { invoke } from "@tauri-apps/api/core";
import type { IQueueApi, NewQueueItem, QueueCounts, QueueItem, QueueItemUpdate, QueuePlace, QueueStatus } from "../shared/queue_api";

export interface RawQueueItem {
    id: number;
    model_id: number;
    quantity: number;
    notes: string|null;
    status: QueueStatus;
    added: string;
    finished: string|null;
}

export function parseRawQueueItem(raw: RawQueueItem) : QueueItem {
    return {
        id: raw.id,
        modelId: raw.model_id,
        quantity: raw.quantity,
        notes: raw.notes,
        status: raw.status,
        added: new Date(raw.added),
        finished: raw.finished ? new Date(raw.finished) : null,
    };
}

export function convertNewQueueItemsToRaw(items : NewQueueItem[]) {
    return items.map(item => ({ model_id: item.modelId, quantity: item.quantity, notes: item.notes }));
}

export class QueueApi implements IQueueApi {
    async getQueue(includeFinished: boolean): Promise<QueueItem[]> {
        let raw = await invoke<RawQueueItem[]>("get_queue", { includeFinished });
        return raw.map(item => parseRawQueueItem(item));
    }

    async getQueueCounts(): Promise<QueueCounts> {
        return await invoke("get_queue_counts");
    }

    async addToQueue(items: NewQueueItem[], place: QueuePlace): Promise<void> {
        await invoke("add_to_queue", { items: convertNewQueueItemsToRaw(items), place });
    }

    async updateQueueItem(id: number, update: QueueItemUpdate): Promise<void> {
        await invoke("update_queue_item", { id, update });
    }

    async moveQueueItem(id: number, place: QueuePlace): Promise<void> {
        await invoke("move_queue_item", { id, place });
    }

    async removeFromQueue(ids: number[]): Promise<void> {
        await invoke("remove_from_queue", { ids });
    }

    async clearFinishedQueue(): Promise<void> {
        await invoke("clear_finished_queue");
    }
}
