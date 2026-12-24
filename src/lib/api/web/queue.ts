import type { IQueueApi, NewQueueItem, QueueCounts, QueueItem, QueueItemUpdate, QueuePlace } from "../shared/queue_api";
import { HttpMethod, type IServerRequestApi } from "../shared/server_request_api";
import { convertNewQueueItemsToRaw, parseRawQueueItem, type RawQueueItem } from "../tauri/queue";

export class WebQueueApi implements IQueueApi {
    private requestApi : IServerRequestApi;

    constructor(requestApi : IServerRequestApi) {
        this.requestApi = requestApi;
    }

    async getQueue(includeFinished: boolean): Promise<QueueItem[]> {
        let raw = await this.requestApi.request<RawQueueItem[]>("/queue", HttpMethod.GET, { include_finished: includeFinished });
        return raw.map(item => parseRawQueueItem(item));
    }

    async getQueueCounts(): Promise<QueueCounts> {
        return await this.requestApi.request<QueueCounts>("/queue/count", HttpMethod.GET);
    }

    async addToQueue(items: NewQueueItem[], place: QueuePlace): Promise<void> {
        await this.requestApi.request<void>("/queue", HttpMethod.POST, { items: convertNewQueueItemsToRaw(items), place });
    }

    async updateQueueItem(id: number, update: QueueItemUpdate): Promise<void> {
        await this.requestApi.request<void>(`/queue/${id}`, HttpMethod.PUT, update);
    }

    async moveQueueItem(id: number, place: QueuePlace): Promise<void> {
        await this.requestApi.request<void>(`/queue/${id}/position`, HttpMethod.PUT, { place });
    }

    async removeFromQueue(ids: number[]): Promise<void> {
        await this.requestApi.request<void>("/queue", HttpMethod.DELETE, { ids });
    }

    async clearFinishedQueue(): Promise<void> {
        await this.requestApi.request<void>("/queue/finished", HttpMethod.DELETE);
    }
}
