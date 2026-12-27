import { IHostApi, Platform } from "../shared/host_api";
import { getVersion } from '@tauri-apps/api/app';

// Set in vite.config.js
declare const __BUILD_COMMIT__: string;

export class HostApi implements IHostApi {
    async getPlatform(): Promise<Platform> {
        return Platform.TauriOfflineDesktop;
    }

    async getVersion(): Promise<string> {
        return `${await getVersion()} (${__BUILD_COMMIT__})`;
    }
}