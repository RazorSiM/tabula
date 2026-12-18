--!nonstrict
-- Bar widget for Tabula: polls `tabula ctl status --json` asynchronously.

noctalia.setUpdateInterval(2000)

local function applyStatus(st)
    if type(st) ~= "table" then
        barWidget.setGlyph("file-text")
        barWidget.setText("Tabula")
        return
    end
    if st.state == "unlocked" then
        barWidget.setGlyph("file-text")
        if st.active_note and st.active_note.title and st.active_note.title ~= "" then
            barWidget.setText(st.active_note.title)
        else
            barWidget.setText("Tabula")
        end
    elseif st.state == "locked" then
        barWidget.setGlyph("lock")
        barWidget.setText("Locked")
    else
        barWidget.setGlyph("file-text")
        barWidget.setText("Tabula")
    end
end

function update()
    noctalia.runAsync({ "tabula", "ctl", "status", "--json" }, function(result)
        if type(result) == "table" and result.stdout and result.stdout ~= "" then
            local ok, data = pcall(noctalia.json.decode, result.stdout)
            if ok and type(data) == "table" then
                applyStatus(data)
                return
            end
        end
        applyStatus(nil)
    end)
end

function onClick()
    noctalia.runAsync({ "noctalia", "msg", "panel-toggle", "tabula/tabula:panel" })
end

function onRightClick()
    noctalia.runAsync({ "tabula", "ctl", "lock" }, function()
        update()
    end)
end
