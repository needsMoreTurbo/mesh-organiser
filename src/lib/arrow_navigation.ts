// Finds the item that an arrow key moves to, from where the items are on the screen.
// Returns its index, or null when the key isn't for the list. `current` is -1 when nothing is selected
export function getArrowTarget(event: KeyboardEvent, container: HTMLElement|undefined, current: number, isList: boolean, onlyWhenFocused: boolean = false): number|null {
    const horizontal = event.key === "ArrowLeft" || event.key === "ArrowRight";
    const vertical = event.key === "ArrowUp" || event.key === "ArrowDown";

    if (!container || (!horizontal && !vertical) || (horizontal && isList) || event.defaultPrevented) {
        return null;
    }

    if (event.shiftKey || event.ctrlKey || event.altKey || event.metaKey) {
        return null;
    }

    // Text fields, menus and dialogs use the arrow keys themselves
    const active = document.activeElement;

    if (!container.contains(active) && (onlyWhenFocused || (active && active !== document.body))) {
        return null;
    }

    const items = [...container.querySelectorAll<HTMLElement>("[data-arrow-item]")];

    if (items.length <= 0) {
        return null;
    }

    event.preventDefault();

    if (current < 0 || current >= items.length) {
        return 0;
    }

    const step = event.key === "ArrowRight" || event.key === "ArrowDown" ? 1 : -1;

    if (horizontal) {
        return Math.min(Math.max(current + step, 0), items.length - 1);
    }

    // The closest item in the next row. Rows are centered, so a shorter one doesn't line up with the others
    const from = items[current].getBoundingClientRect();
    const center = from.left + from.width / 2;
    let target = current;
    let rowTop: number|null = null;
    let distance = Infinity;

    for (let i = current + step; i >= 0 && i < items.length; i += step) {
        const rect = items[i].getBoundingClientRect();

        if (Math.abs(rect.top - from.top) < 2) {
            continue;
        }

        rowTop ??= rect.top;

        if (Math.abs(rect.top - rowTop) >= 2) {
            break;
        }

        const newDistance = Math.abs(rect.left + rect.width / 2 - center);

        if (newDistance < distance) {
            distance = newDistance;
            target = i;
        }
    }

    return target;
}

export function scrollToArrowItem(container: HTMLElement, index: number) {
    container.querySelectorAll<HTMLElement>("[data-arrow-item]")[index]?.scrollIntoView({ block: "nearest" });
}
