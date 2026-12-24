--!nonstrict
-- Control Center shortcut tile for Tabula.

noctalia.setUpdateInterval(3000)

local isRunning = false

function update()
    noctalia.runAsync({ "tabula", "ctl", "status", "--json" }, function(result)
        local unlocked = false
        isRunning = false
        if type(result) == "table" and result.stdout and result.stdout ~= "" then
            local ok, data = pcall(noctalia.json.decode, result.stdout)
            if ok and type(data) == "table" then
                isRunning = data.running == true
                unlocked = data.state == "unlocked"
            end
        end
        shortcut.setIcon(unlocked and "file-text" or "lock", "lock")
        shortcut.setLabel("Tabula")
        shortcut.setActive(unlocked)
    end)
end

function onClick()
    if isRunning then
        noctalia.runAsync({ "tabula", "ctl", "focus" })
    else
        noctalia.runAsync("tabula &")
    end
end
