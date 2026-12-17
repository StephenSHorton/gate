-- Runs after the plugin (see prelude.luau): a request that never reaches gate serve. The prelude's
-- RequestAsync always errors, as Studio's does when it refuses the address or nothing listens.
local SAID = {}
warn = function(...)
	table.insert(SAID, table.concat({ ... }, " "))
end

-- a real place: no serve running is normal, so nothing is said
IS_COPY = false
assert(begin() == false, "FAIL: begin said it connected")
assert(#SAID == 0, "FAIL: a real place complained: " .. tostring(SAID[1]))

-- a copy: the reason, once
IS_COPY, COPY_ID = true, "a"
assert(begin() == false and begin() == false, "FAIL: begin said it connected")
assert(#SAID == 1, "FAIL: a copy said it " .. #SAID .. " times")
assert(string.find(SAID[1], "can't reach gate serve", 1, true) and string.find(SAID[1], "no network in plugin tests", 1, true), "FAIL: no reason in: " .. SAID[1])
print("all plugin checks passed")
