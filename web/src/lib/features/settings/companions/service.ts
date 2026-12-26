// What the packaged Linux service can't do yet, said ahead of the downloads folder: for the install
// dialog and the wizard, which load it only where it's so.
import { m } from '$lib/paraglide/messages.js';

export const serviceWords = (): string => m.settings_companions_downloads_service();
