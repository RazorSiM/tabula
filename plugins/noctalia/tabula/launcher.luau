--!nonstrict
-- /tb launcher provider for Tabula:
--   /tb              -> recent notes
--   /tb <query>      -> FTS5 search
--   /tb + <text>     -> quick-create a new note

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

function onQuery(query)
    local trimmed = (query or ""):gsub("^%s+", ""):gsub("%s+$", "")

    if trimmed:sub(1, 2) == "+ " and #trimmed > 2 then
        local text = trimmed:sub(3)
        launcher.setResults(query, {
            {
                id = "create:" .. text,
                title = "New note: " .. text,
                subtitle = "Create in Tabula store",
                glyph = "plus",
            },
        })
        return
    end

    local argv
    if trimmed == "" then
        argv = { "tabula", "ctl", "list", "--limit", "8", "--json" }
    else
        argv = { "tabula", "ctl", "search", trimmed, "--limit", "8", "--json" }
    end

    noctalia.runAsync(argv, function(result)
        local results = {}
        local data = result and decodeJson(result.stdout)

        if data and data.ok == false and data.error then
            if data.error.code == "locked" then
                table.insert(results, {
                    id = "action:unlock",
                    title = "Tabula is locked",
                    subtitle = "Press Enter to focus Unlock prompt",
                    glyph = "lock",
                })
            elseif data.error.code == "not_running" then
                table.insert(results, {
                    id = "action:launch",
                    title = "Tabula is not running",
                    subtitle = "Press Enter to launch Tabula",
                    glyph = "player-play",
                })
            end
            launcher.setResults(query, results)
            return
        end

        local items = (data and (data.hits or data.notes)) or {}
        for _, item in ipairs(items) do
            table.insert(results, {
                id = "open:" .. tostring(item.id),
                title = item.title or "(untitled)",
                subtitle = item.snippet or "",
                glyph = "file-text",
            })
        end

        if #results == 0 and trimmed ~= "" then
            table.insert(results, {
                id = "create:" .. trimmed,
                title = 'Create "' .. trimmed .. '"',
                subtitle = "No matches — press Enter to create a new note",
                glyph = "plus",
            })
        end

        launcher.setResults(query, results)
    end)
end

function onActivate(id)
    if id == "action:unlock" then
        noctalia.runAsync({ "tabula", "ctl", "focus" })
    elseif id == "action:launch" then
        noctalia.runAsync("tabula &")
    elseif id:sub(1, 7) == "create:" then
        local text = id:sub(8)
        noctalia.runAsync({ "tabula", "ctl", "new", "--title", text, "--open", "--focus" }, function(res)
            if res and res.exitCode == 2 then
                noctalia.runAsync("tabula &")
            end
        end)
    elseif id:sub(1, 5) == "open:" then
        local note_id = id:sub(6)
        noctalia.runAsync({ "tabula", "ctl", "open", note_id }, function(res)
            if res and res.exitCode == 2 then
                noctalia.runAsync("tabula &")
            end
        end)
    end
end
