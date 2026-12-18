--!nonstrict
-- Side panel for Tabula: status, quick actions, and recent notes list.

local statusState = { running = false, state = "stopped" }
local notesList = {}
local errorMsg = nil

local function decodeJson(raw)
    if type(raw) ~= "string" or raw == "" then
        return nil
    end
    local ok, data = pcall(noctalia.json.decode, raw)
    if ok and type(data) == "table" then
        return data
    end
    return nil
end

function render()
    local children = {
        ui.row({ gap = 8, align = "center" }, {
            ui.glyph({ name = statusState.state == "locked" and "lock" or "file-text", size = 18 }),
            ui.label({ text = "Tabula (" .. tostring(statusState.state) .. ")", fontWeight = "bold" }),
        }),
        ui.row({ gap = 8, align = "center" }, {
            ui.button({
                text = statusState.running and "Focus" or "Launch",
                variant = "primary",
                onClick = "onFocusOrLaunch",
            }),
            ui.button({
                text = "New Note",
                onClick = "onNewNote",
            }),
            ui.button({
                text = "Lock",
                variant = "ghost",
                onClick = "onLock",
            }),
        }),
        ui.separator({}),
    }

    if errorMsg then
        table.insert(children, ui.label({ text = errorMsg }))
    elseif #notesList == 0 then
        table.insert(children, ui.label({ text = "No notes yet." }))
    else
        for idx, note in ipairs(notesList) do
            if idx > 10 then
                break
            end
            table.insert(children, ui.button({
                text = note.title or "(untitled)",
                variant = "ghost",
                onClick = "onOpenNote_" .. tostring(note.id),
            }))
        end
    end

    panel.render(ui.column({ gap = 10, padding = 16, align = "stretch" }, children))
end

local function refresh()
    noctalia.runAsync({ "tabula", "ctl", "status", "--json" }, function(res)
        local st = res and decodeJson(res.stdout)
        if st then
            statusState = st
        end
        render()
    end)
    noctalia.runAsync({ "tabula", "ctl", "list", "--limit", "10", "--json" }, function(res)
        local data = res and decodeJson(res.stdout)
        if data and data.ok == false and data.error then
            notesList = {}
            errorMsg = data.error.message or "Store unavailable"
        elseif data and type(data.notes) == "table" then
            notesList = data.notes
            errorMsg = nil
        end
        render()
    end)
end

function onOpen(_context)
    render()
    refresh()
end

function onFocusOrLaunch()
    if statusState.running then
        noctalia.runAsync({ "tabula", "ctl", "focus" })
    else
        noctalia.runAsync("tabula &")
    end
    panel.close()
end

function onNewNote()
    noctalia.runAsync({ "tabula", "ctl", "new", "--open", "--focus" })
    panel.close()
end

function onLock()
    noctalia.runAsync({ "tabula", "ctl", "lock" }, function()
        refresh()
    end)
end

setmetatable(_G, {
    __index = function(_, key)
        if type(key) == "string" and key:sub(1, 11) == "onOpenNote_" then
            local noteId = key:sub(12)
            return function()
                noctalia.runAsync({ "tabula", "ctl", "open", noteId })
                panel.close()
            end
        end
        return nil
    end,
})
