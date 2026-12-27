# Mesh Organiser

Competes with your downloads folder for storing 3d models. Available both as a desktop app or as a web server. [A web-based demo is available for testing](https://meshdemo.suchmeme.nl/)

![Preview image](./readme/app.png)

## Install

Download for:
- [Windows](https://github.com/suchmememanyskill/mesh-organiser/releases/download/v2.1.1/Mesh.Organiser_2.1.1_x64_en-US.msi) (.msi)
- Macos
    - [aarch64/Arm based chips (M-line)](https://github.com/suchmememanyskill/mesh-organiser/releases/download/v2.1.1/Mesh.Organiser_2.1.1_aarch64.dmg)
    - [x64/Intel based chips](https://github.com/suchmememanyskill/mesh-organiser/releases/download/v2.1.1/Mesh.Organiser_2.1.1_x64.dmg)
- Linux
    - [Debian/Ubuntu](https://github.com/suchmememanyskill/mesh-organiser/releases/download/v2.1.1/Mesh.Organiser_2.1.1_amd64.deb) (.deb)
    - [Fedora/RHEL](https://github.com/suchmememanyskill/mesh-organiser/releases/download/v2.1.1/Mesh.Organiser-2.1.1-1.x86_64.rpm) (.rpm)
    - Note: Only slicers installed via flatpak are supported

See the [Releases](https://github.com/suchmememanyskill/mesh-organiser/releases) tab for more downloads and release notes

## Install (Server)

Mesh Organiser is also available to be hosted as a website by making use of a server running Docker. See the [Web folder](./web/README.md) for server installation instructions.

## Support/Donate

If you like this program, consider [boosting the logo's model on makerworld](https://makerworld.com/en/models/1298078-mesh-organiser-logo-cardboard-box#profileId-1329865) for free

If you really like this program, consider donating on [Ko-Fi](https://ko-fi.com/suchmememanyskill)

## Site integrations

Note: To open 'Open in ...' links from these websites, you need to enable them in settings. By default they are disabled to not overwrite any integrations you may currently have.

### [Thingiverse](https://www.thingiverse.com/)
- Redirect 'Open in Cura' to app (see settings)
- Import .zip (models only)
    - Will automatically make group with .zip name

### [Printables](https://www.printables.com)
- Redirect 'Open in PrusaSlicer' (and other slicers) to app (see settings)
    - When using redirect from Printables, the link field is automatically filled
- Import .zip (models only)
    - Will automatically make group with .zip name

### [Makerworld](https://makerworld.com)
- Redirect 'Open in Bambu Studio' to app (see settings)
- Ability to extract both model and thumbnail image (see settings)

## Additional features

- Compresses imported models to save disk space
- Hold Shift/Control to select multiple models or groups at once
- Import .step files (thumbnail generation does not work yet for .step files) (see settings, disabled by default)
- Import .gcode files
- Open slicer after importing from website (see settings, disabled by default)
- Supported slicers: PrusaSlicer, OrcaSlicer, Snapmaker Orca, Cura, Bambu Studio
    - Request more via the [Issues tab](https://github.com/suchmememanyskill/mesh-organiser/issues)
- Deduplicates imported models using a hash
    - Importing the same model twice will not duplicate it; it'll be registered as the same model
- Syncing between the desktop and [server/web](./web/README.md) version
- Print queue: an ordered list of what to print next, with quantities and notes (see [Print queue](#print-queue))

## AI access (MCP)

AI assistants such as Claude Code and Claude Desktop can search, label, group, import and export models using the [Model Context Protocol](https://modelcontextprotocol.io/). The desktop app must be open for this to work. For the server, see [AI access in the web folder](./web/README.md#ai-access-mcp).

Setup:
1. Open **Settings** and tick **Allow AI assistants to connect** in the **AI access (MCP)** card. It is off by default.
2. Enter a name for the token, choose its access level and click **Create token**.
3. For Claude Code, run the `claude mcp add ...` command that is shown. For Claude Desktop, open **For Claude Desktop** below it and follow the steps there. The token is only shown once, so copy what you need before you dismiss it.

Claude Desktop connects through [mcp-remote](https://www.npmjs.com/package/mcp-remote), a program by a third party that needs [Node.js](https://nodejs.org). Your token is saved in Claude Desktop's configuration file.

The app listens on `127.0.0.1` only, so only this computer can connect. The default port is 35386 and can be changed in the same card. Requests still need the token, because other programs on your computer can reach localhost.

Access levels:

Level|What the assistant can do
---|---
Read only|Search, view and list models, groups, labels and the print queue, view thumbnails, and export copies to a temporary folder
Read + edit (default)|Also change model details, labels and groups, import models, change the print queue, export to a folder you name, and open models in a slicer
Read, edit + delete|Also delete models and labels, and ungroup models

Tokens:
- A token always acts as the user who created it.
- Changing a password does not revoke tokens. Revoke them in **Settings** with the trash button next to the token.
- With an online account, the card manages the server's tokens instead. A local listener that is already on keeps running and can only be turned off from the local account.

Importing:
- From a URL, only direct links to a model file or a zip. Pages on sites such as Printables or MakerWorld do not work.
- From a path on your computer: files and folders can be imported. The original files are never moved or deleted. On Windows, a folder on another computer needs a drive letter.

Exporting:
- Copies go to a temporary folder, or to a folder you name. Existing files are never overwritten. On Windows, a folder on another computer needs a drive letter. The app cleans up the temporary folder, so ask for a folder to keep the files.
- Models open in the slicer chosen in **Settings**, or in another installed one that you name.
- With **Label exported models as printed** on, exported and opened models are marked as printed, unless the token is read only.

Example prompts:
- `Label my unlabelled models by what they look like`
- `Group the models that have no group by subject`
- `Import the STL files in ~/Downloads/benchy and put them in a group called Boats`
- `Write a short description for each model that has none, based on its thumbnail`
- `Open my benchy in OrcaSlicer`
- `Export everything labelled Gifts to ~/Prints`
- `Queue three of the cable clips and put them first`
- `The benchy is done, start the next one`

After an assistant changes the library, press **Refresh** on the notice the app shows to see the changes.

### Print queue

The print queue is one list for all your printers. Add models from the app with the right-click menu, or let an assistant add, reorder, change and remove items. Finishing an item marks its model as printed.

Tick items on the **Print Queue** page to open them together in your slicer, or in a folder in the desktop app. This doesn't change their status.

Limits:
- On a server with several accounts, each account has its own queue, because each has its own library.
- Sync does not copy the queue. If the desktop app keeps an offline copy of a server library, that copy has a separate queue.

## Credits

Developed by [Sims](https://github.com/suchmememanyskill)
- With development help from [dorkeline](https://github.com/dorkeline) and Ajadaz
- With testing help from atomique13, ioan18 and einso

Links:
- [Thumbnail Generator](https://github.com/suchmememanyskill/mesh-thumbnail)
- [Report an issue / Request a feature](https://github.com/suchmememanyskill/mesh-organiser/issues)