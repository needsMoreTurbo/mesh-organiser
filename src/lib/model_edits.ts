import type { ILabelApi, LabelMeta } from "./api/shared/label_api";
import { defaultModelFilter, type IModelApi, type Model } from "./api/shared/model_api";

/** What the user changed on a model. Only this is saved, as the rest of the page's copy may be outdated. */
export interface ModelEdit {
    name?: string;
    link?: string|null;
    description?: string|null;
    printed?: boolean;
    favorite?: boolean;
    /** Per label id, whether the model should have it */
    labels?: Map<number, { label: LabelMeta, applied: boolean }>;
}

const SAVE_DELAY_MS = 700;

// Both are per model id. Switching to another user reloads the page, which clears them
const unsaved = new Map<number, { edit: ModelEdit, timer?: number }>();
const lastSave = new Map<number, Promise<unknown>>();

/** Saving reads a model and then writes it, so two saves of the same model must not overlap */
function oneAtATime<T>(modelId: number, save: () => Promise<T>): Promise<T> {
    const result = (lastSave.get(modelId) ?? Promise.resolve()).then(save);
    const done = result.then(() => {}, () => {}).then(() => {
        if (lastSave.get(modelId) === done) {
            lastSave.delete(modelId);
        }
    });

    lastSave.set(modelId, done);
    return result;
}

function merge(older: ModelEdit, newer: ModelEdit): ModelEdit {
    return { ...older, ...newer, labels: new Map([...older.labels ?? [], ...newer.labels ?? []]) };
}

/** Saves an edit on top of how the model is stored right now. Does nothing if the model no longer exists. */
export function saveModelEdit(modelApi: IModelApi, labelApi: ILabelApi, modelId: number, edit: ModelEdit): Promise<void> {
    return oneAtATime(modelId, async () => {
        const [model] = await modelApi.getModels({ ...defaultModelFilter(), modelIds: [modelId] }, 1, 1);

        if (!model) {
            return;
        }

        await modelApi.editModel({
            ...model,
            // A model can't be without a name, so an emptied field is not saved
            name: edit.name || model.name,
            link: edit.link !== undefined ? edit.link : model.link,
            description: edit.description !== undefined ? edit.description : model.description,
            flags: { printed: edit.printed ?? model.flags.printed, favorite: edit.favorite ?? model.flags.favorite },
        });

        if (edit.labels?.size) {
            const labels = model.labels.filter(x => !edit.labels!.has(x.id));
            labels.push(...[...edit.labels.values()].filter(x => x.applied).map(x => x.label));
            await labelApi.setLabelsOnModel(labels, model);
        }
    });
}

/** Saves an edit once the user has paused for a moment. */
export function saveModelEditSoon(modelApi: IModelApi, labelApi: ILabelApi, model: Model, edit: ModelEdit, onSaved: () => unknown) {
    const id = model.id;
    const waiting = unsaved.get(id);
    window.clearTimeout(waiting?.timer);

    const timer = window.setTimeout(async () => {
        const { edit } = unsaved.get(id)!;
        unsaved.delete(id);

        try {
            await saveModelEdit(modelApi, labelApi, id, edit);
        }
        catch (e) {
            // Goes along with the next edit of this model
            const newer = unsaved.get(id);
            unsaved.set(id, { edit: merge(edit, newer?.edit ?? {}), timer: newer?.timer });
            throw e;
        }

        await onSaved();
    }, SAVE_DELAY_MS);

    unsaved.set(id, { edit: merge(waiting?.edit ?? {}, edit), timer });
}
