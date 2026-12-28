-- Generated from tests/lua/cases.txt by build.py.
probeCases = {}
probeCases.lua = {
  { [=[_VERSION]=], [=[]=], function() return _VERSION end }, -- 6
  { [=[1 // 0.3]=], [=[]=], function() return 1 // 0.3 end }, -- 7
  { [=[7 // -2]=], [=[]=], function() return 7 // -2 end }, -- 8
  { [=[7 % -3]=], [=[]=], function() return 7 % -3 end }, -- 9
  { [=[-7 % 3]=], [=[]=], function() return -7 % 3 end }, -- 10
  { [=[5.5 % -2]=], [=[]=], function() return 5.5 % -2 end }, -- 11
  { [=[1 / 0]=], [=[]=], function() return 1 / 0 end }, -- 12
  { [=[2^53]=], [=[]=], function() return 2^53 end }, -- 13
  { [=[1e15]=], [=[]=], function() return 1e15 end }, -- 14
  { [=[1e100]=], [=[]=], function() return 1e100 end }, -- 15
  { [=[3 | 4]=], [=[]=], function() return 3 | 4 end }, -- 16
  { [=["10" + 5]=], [=[]=], function() return "10" + 5 end }, -- 17
  { [=["0x10" + 0]=], [=[]=], function() return "0x10" + 0 end }, -- 18
  { [=["3.0" + 1]=], [=[]=], function() return "3.0" + 1 end }, -- 19
  { [=[10 .. ""]=], [=[]=], function() return 10 .. "" end }, -- 20
  { [=[1.0 .. ""]=], [=[]=], function() return 1.0 .. "" end }, -- 21
  { [=[-0.0 .. ""]=], [=[]=], function() return -0.0 .. "" end }, -- 22
  { [=[1e15 .. ""]=], [=[]=], function() return 1e15 .. "" end }, -- 23
  { [=[1e16 .. ""]=], [=[]=], function() return 1e16 .. "" end }, -- 24
  { [=[0.1 .. ""]=], [=[]=], function() return 0.1 .. "" end }, -- 25
  { [=[123456789012 .. ""]=], [=[]=], function() return 123456789012 .. "" end }, -- 26
  { [=[2^63 .. ""]=], [=[]=], function() return 2^63 .. "" end }, -- 27
  { [=[tostring(1/3)]=], [=[]=], function() return tostring(1/3) end }, -- 28
  { [=[tostring(100000000000000)]=], [=[]=], function() return tostring(100000000000000) end }, -- 29
  { [=[tostring(1e14)]=], [=[]=], function() return tostring(1e14) end }, -- 30
  { [=[tostring(3.14159265358979)]=], [=[]=], function() return tostring(3.14159265358979) end }, -- 31
  { [=[tostring(nil)]=], [=[]=], function() return tostring(nil) end }, -- 32
  { [=[tostring(true)]=], [=[]=], function() return tostring(true) end }, -- 33
  { [=[tonumber("  12  ")]=], [=[]=], function() return tonumber("  12  ") end }, -- 34
  { [=[tonumber("1e2")]=], [=[]=], function() return tonumber("1e2") end }, -- 35
  { [=[tonumber("0x1p4")]=], [=[]=], function() return tonumber("0x1p4") end }, -- 36
  { [=[tonumber("z", 36)]=], [=[]=], function() return tonumber("z", 36) end }, -- 37
  { [=[tonumber("")]=], [=[]=], function() return tonumber("") end }, -- 38
  { [=[tonumber("12a")]=], [=[]=], function() return tonumber("12a") end }, -- 39
  { [=[tonumber(nil)]=], [=[]=], function() return tonumber(nil) end }, -- 40
  { [=[math.maxinteger]=], [=[]=], function() return math.maxinteger end }, -- 41
  { [=[math.mininteger]=], [=[]=], function() return math.mininteger end }, -- 42
  { [=[math.maxinteger + 1]=], [=[]=], function() return math.maxinteger + 1 end }, -- 43
  { [=[math.floor(3.7)]=], [=[]=], function() return math.floor(3.7) end }, -- 44
  { [=[math.floor(-3.7)]=], [=[]=], function() return math.floor(-3.7) end }, -- 45
  { [=[math.floor(1e100)]=], [=[]=], function() return math.floor(1e100) end }, -- 46
  { [=[math.ceil(3.2)]=], [=[]=], function() return math.ceil(3.2) end }, -- 47
  { [=[math.max(1, 2.5)]=], [=[]=], function() return math.max(1, 2.5) end }, -- 48
  { [=[math.max(2, 2.0)]=], [=[]=], function() return math.max(2, 2.0) end }, -- 49
  { [=[math.min()]=], [=[]=], function() return math.min() end }, -- 50
  { [=[math.abs(-5)]=], [=[]=], function() return math.abs(-5) end }, -- 51
  { [=[math.abs(-5.5)]=], [=[]=], function() return math.abs(-5.5) end }, -- 52
  { [=[math.fmod(-7, 3)]=], [=[]=], function() return math.fmod(-7, 3) end }, -- 53
  { [=[math.fmod(7, 0)]=], [=[]=], function() return math.fmod(7, 0) end }, -- 54
  { [=[math.modf(3.7)]=], [=[]=], function() return math.modf(3.7) end }, -- 55
  { [=[math.modf(-1/0)]=], [=[]=], function() return math.modf(-1/0) end }, -- 56
  { [=[math.tointeger(3.0)]=], [=[]=], function() return math.tointeger(3.0) end }, -- 57
  { [=[math.tointeger(3.5)]=], [=[]=], function() return math.tointeger(3.5) end }, -- 58
  { [=[math.type(1)]=], [=[]=], function() return math.type(1) end }, -- 59
  { [=[math.type(1.0)]=], [=[]=], function() return math.type(1.0) end }, -- 60
  { [=[math.type("1")]=], [=[]=], function() return math.type("1") end }, -- 61
  { [=[math.sqrt(-1)]=], [=[]=], function() return math.sqrt(-1) end }, -- 62
  { [=[math.atan(1, 2)]=], [=[]=], function() return math.atan(1, 2) end }, -- 63
  { [=[math.log(8, 2)]=], [=[]=], function() return math.log(8, 2) end }, -- 64
  { [=[math.ult(1, -1)]=], [=[]=], function() return math.ult(1, -1) end }, -- 65
  { [=[math.pow]=], [=[]=], function() return math.pow end }, -- 66
  { [=[math.cosh]=], [=[]=], function() return math.cosh end }, -- 67
  { [=[math.ldexp]=], [=[]=], function() return math.ldexp end }, -- 68
  { [=[math.log10]=], [=[]=], function() return math.log10 end }, -- 69
  { [=[math.random()]=], [=[~]=], function() return math.random() end }, -- 70
  { [=[math.random(10)]=], [=[~]=], function() return math.random(10) end }, -- 71
  { [=[math.random(5, 5)]=], [=[]=], function() return math.random(5, 5) end }, -- 72
  { [=[math.random(2, 1)]=], [=[]=], function() return math.random(2, 1) end }, -- 73
  { [=[math.random(0)]=], [=[]=], function() return math.random(0) end }, -- 74
  { [=[string.format("%d", 3.0)]=], [=[]=], function() return string.format("%d", 3.0) end }, -- 75
  { [=[string.format("%d", 3.5)]=], [=[]=], function() return string.format("%d", 3.5) end }, -- 76
  { [=[string.format("%5.2f|%-5d|%05d", 3.14159, 42, 42)]=], [=[]=], function() return string.format("%5.2f|%-5d|%05d", 3.14159, 42, 42) end }, -- 77
  { [=[string.format("%g", 1e20)]=], [=[]=], function() return string.format("%g", 1e20) end }, -- 78
  { [=[string.format("%s %s", 1, 1.0)]=], [=[]=], function() return string.format("%s %s", 1, 1.0) end }, -- 79
  { [=[string.format("%s", nil)]=], [=[]=], function() return string.format("%s", nil) end }, -- 80
  { [=[string.format("%s")]=], [=[]=], function() return string.format("%s") end }, -- 81
  { [=[string.format("%q", "a\nb\"c")]=], [=[]=], function() return string.format("%q", "a\nb\"c") end }, -- 82
  { [=[string.format("%x", -1)]=], [=[]=], function() return string.format("%x", -1) end }, -- 83
  { [=[string.format("%c%c", 65, 66)]=], [=[]=], function() return string.format("%c%c", 65, 66) end }, -- 84
  { [=[string.format("%i", 42)]=], [=[]=], function() return string.format("%i", 42) end }, -- 85
  { [=[string.format("%s", {}) ~= nil]=], [=[]=], function() return string.format("%s", {}) ~= nil end }, -- 86
  { [=[string.rep("ab", 3, ",")]=], [=[]=], function() return string.rep("ab", 3, ",") end }, -- 87
  { [=[string.rep("x", -1)]=], [=[]=], function() return string.rep("x", -1) end }, -- 88
  { [=[string.find("hello world", "o w")]=], [=[]=], function() return string.find("hello world", "o w") end }, -- 89
  { [=[string.find("hello", "l+")]=], [=[]=], function() return string.find("hello", "l+") end }, -- 90
  { [=[string.find("a.b", ".", 1, true)]=], [=[]=], function() return string.find("a.b", ".", 1, true) end }, -- 91
  { [=[string.find("", "")]=], [=[]=], function() return string.find("", "") end }, -- 92
  { [=[string.find("abc", "b", -1)]=], [=[]=], function() return string.find("abc", "b", -1) end }, -- 93
  { [=[string.match("key = value", "(%w+)%s*=%s*(%w+)")]=], [=[]=], function() return string.match("key = value", "(%w+)%s*=%s*(%w+)") end }, -- 94
  { [=[string.match("2024-01-02", "(%d+)-(%d+)-(%d+)")]=], [=[]=], function() return string.match("2024-01-02", "(%d+)-(%d+)-(%d+)") end }, -- 95
  { [=[string.match("abc", "()b()")]=], [=[]=], function() return string.match("abc", "()b()") end }, -- 96
  { [=[string.gsub("hello world", "o", "0")]=], [=[]=], function() return string.gsub("hello world", "o", "0") end }, -- 97
  { [=[string.gsub("hello", "", "-")]=], [=[]=], function() return string.gsub("hello", "", "-") end }, -- 98
  { [=[string.gsub("abc", "%w", { a = "1", b = true })]=], [=[]=], function() return string.gsub("abc", "%w", { a = "1", b = true }) end }, -- 99
  { [=[string.gsub("abc", "%w", function(c) return c .. c end)]=], [=[]=], function() return string.gsub("abc", "%w", function(c) return c .. c end) end }, -- 100
  { [=[string.gsub("hello world", "(%w+)", "<%1>")]=], [=[]=], function() return string.gsub("hello world", "(%w+)", "<%1>") end }, -- 101
  { [=[string.gsub("abc", "(", "x")]=], [=[]=], function() return string.gsub("abc", "(", "x") end }, -- 102
  { [=[string.byte("abc", 1, -1)]=], [=[]=], function() return string.byte("abc", 1, -1) end }, -- 103
  { [=[string.char(72, 105)]=], [=[]=], function() return string.char(72, 105) end }, -- 104
  { [=[string.char(256)]=], [=[]=], function() return string.char(256) end }, -- 105
  { [=[string.upper("aBc")]=], [=[]=], function() return string.upper("aBc") end }, -- 106
  { [=[string.reverse("abc")]=], [=[]=], function() return string.reverse("abc") end }, -- 107
  { [=[string.sub("hello", -3)]=], [=[]=], function() return string.sub("hello", -3) end }, -- 108
  { [=[string.sub("hello", 2, 10)]=], [=[]=], function() return string.sub("hello", 2, 10) end }, -- 109
  { [=[string.len("\0ab")]=], [=[]=], function() return string.len("\0ab") end }, -- 110
  { [=[("x"):rep(3)]=], [=[]=], function() return ("x"):rep(3) end }, -- 111
  { [=[#"ünï"]=], [=[]=], function() return #"ünï" end }, -- 112
  { [=[utf8.len("ünï")]=], [=[]=], function() return utf8.len("ünï") end }, -- 113
  { [=[utf8.char(252, 8364)]=], [=[]=], function() return utf8.char(252, 8364) end }, -- 114
  { [=[utf8.codepoint("ü")]=], [=[]=], function() return utf8.codepoint("ü") end }, -- 115
  { [=[utf8.len("\xff")]=], [=[]=], function() return utf8.len("\xff") end }, -- 116
  { [=[table.concat({ 1, 2.0, "x" }, "-")]=], [=[]=], function() return table.concat({ 1, 2.0, "x" }, "-") end }, -- 117
  { [=[table.concat({ 1, {}, 3 })]=], [=[]=], function() return table.concat({ 1, {}, 3 }) end }, -- 118
  { [=[table.concat({ 1, 2, 3 }, ",", 2, 3)]=], [=[]=], function() return table.concat({ 1, 2, 3 }, ",", 2, 3) end }, -- 119
  { [=[table.unpack({ 1, nil, 3 })]=], [=[]=], function() return table.unpack({ 1, nil, 3 }) end }, -- 120
  { [=[table.unpack({ 1, 2, 3 }, 2)]=], [=[]=], function() return table.unpack({ 1, 2, 3 }, 2) end }, -- 121
  { [=[table.pack(1, nil, 3)]=], [=[]=], function() return table.pack(1, nil, 3) end }, -- 122
  { [=[(function() local t = { 3, 1, 2 } table.sort(t) return t end)()]=], [=[]=], function() return (function() local t = { 3, 1, 2 } table.sort(t) return t end)() end }, -- 123
  { [=[(function() local t = { 3, 1, 2 } table.sort(t, function(a, b) return a > b end) return t end)()]=], [=[]=], function() return (function() local t = { 3, 1, 2 } table.sort(t, function(a, b) return a > b end) return t end)() end }, -- 124
  { [=[(function() local t = { 1, "a" } table.sort(t) return t end)()]=], [=[]=], function() return (function() local t = { 1, "a" } table.sort(t) return t end)() end }, -- 125
  { [=[(function() local t = { 1, 2, 3 } return table.remove(t, 1), t end)()]=], [=[]=], function() return (function() local t = { 1, 2, 3 } return table.remove(t, 1), t end)() end }, -- 126
  { [=[(function() local t = { 1, 2, 3 } return table.remove(t, 7), t end)()]=], [=[]=], function() return (function() local t = { 1, 2, 3 } return table.remove(t, 7), t end)() end }, -- 127
  { [=[(function() local t = {} return table.remove(t), t end)()]=], [=[]=], function() return (function() local t = {} return table.remove(t), t end)() end }, -- 128
  { [=[(function() local t = { 1, 3 } table.insert(t, 2, 2) return t end)()]=], [=[]=], function() return (function() local t = { 1, 3 } table.insert(t, 2, 2) return t end)() end }, -- 129
  { [=[(function() local t = { 1, 3 } table.insert(t, 9, 2) return t end)()]=], [=[]=], function() return (function() local t = { 1, 3 } table.insert(t, 9, 2) return t end)() end }, -- 130
  { [=[table.move({ 1, 2, 3 }, 2, 3, 1)]=], [=[]=], function() return table.move({ 1, 2, 3 }, 2, 3, 1) end }, -- 131
  { [=[select("#", nil, nil)]=], [=[]=], function() return select("#", nil, nil) end }, -- 132
  { [=[select(-1, 1, 2, 3)]=], [=[]=], function() return select(-1, 1, 2, 3) end }, -- 133
  { [=[select(2, "a", "b", "c")]=], [=[]=], function() return select(2, "a", "b", "c") end }, -- 134
  { [=[next({})]=], [=[]=], function() return next({}) end }, -- 135
  { [=[rawequal("a", "a")]=], [=[]=], function() return rawequal("a", "a") end }, -- 136
  { [=[rawlen({ 1, 2 })]=], [=[]=], function() return rawlen({ 1, 2 }) end }, -- 137
  { [=[type(print)]=], [=[]=], function() return type(print) end }, -- 138
  { [=[type(load)]=], [=[]=], function() return type(load) end }, -- 139
  { [=[type(loadstring)]=], [=[]=], function() return type(loadstring) end }, -- 140
  { [=[type(dofile)]=], [=[]=], function() return type(dofile) end }, -- 141
  { [=[type(loadfile)]=], [=[]=], function() return type(loadfile) end }, -- 142
  { [=[type(require)]=], [=[]=], function() return type(require) end }, -- 143
  { [=[type(io)]=], [=[]=], function() return type(io) end }, -- 144
  { [=[type(debug)]=], [=[]=], function() return type(debug) end }, -- 145
  { [=[type(package)]=], [=[]=], function() return type(package) end }, -- 146
  { [=[type(os)]=], [=[]=], function() return type(os) end }, -- 147
  { [=[type(collectgarbage)]=], [=[]=], function() return type(collectgarbage) end }, -- 148
  { [=[type(setmetatable)]=], [=[]=], function() return type(setmetatable) end }, -- 149
  { [=[type(coroutine)]=], [=[]=], function() return type(coroutine) end }, -- 150
  { [=[type(_G)]=], [=[]=], function() return type(_G) end }, -- 151
  { [=[type(jarray)]=], [=[]=], function() return type(jarray) end }, -- 152
  { [=[type(jobject)]=], [=[]=], function() return type(jobject) end }, -- 153
  { [=[type(jremove)]=], [=[]=], function() return type(jremove) end }, -- 154
  { [=[type(jsize)]=], [=[]=], function() return type(jsize) end }, -- 155
  { [=[type(jresize)]=], [=[]=], function() return type(jresize) end }, -- 156
  { [=[os.time()]=], [=[~]=], function() return os.time() end }, -- 157
  { [=[os.clock()]=], [=[~]=], function() return os.clock() end }, -- 158
  { [=[os.date()]=], [=[~]=], function() return os.date() end }, -- 159
  { [=[os.time({ year = 2020, month = 1, day = 1, hour = 12 }) ~= nil]=], [=[]=], function() return os.time({ year = 2020, month = 1, day = 1, hour = 12 }) ~= nil end }, -- 160
  { [=[os.getenv]=], [=[]=], function() return os.getenv end }, -- 161
  { [=[os.execute]=], [=[]=], function() return os.execute end }, -- 162
  { [=[pcall(error, "x")]=], [=[]=], function() return pcall(error, "x") end }, -- 163
  { [=[pcall(error, { code = 5 })]=], [=[]=], function() return pcall(error, { code = 5 }) end }, -- 164
  { [=[pcall(error)]=], [=[]=], function() return pcall(error) end }, -- 165
  { [=[select("#", pcall(error))]=], [=[]=], function() return select("#", pcall(error)) end }, -- 166
  { [=[error("plain", 0)]=], [=[]=], function() return error("plain", 0) end }, -- 167
  { [=[error({ code = 1 })]=], [=[]=], function() return error({ code = 1 }) end }, -- 168
  { [=[error()]=], [=[]=], function() return error() end }, -- 169
  { [=[nil + 1]=], [=[]=], function() return nil + 1 end }, -- 170
  { [=[nil .. "x"]=], [=[]=], function() return nil .. "x" end }, -- 171
  { [=[({}).x.y]=], [=[]=], function() return ({}).x.y end }, -- 172
  { [=[undefinedFunction()]=], [=[]=], function() return undefinedFunction() end }, -- 173
  { [=[{} < {}]=], [=[]=], function() return {} < {} end }, -- 174
  { [=[1 < "2"]=], [=[]=], function() return 1 < "2" end }, -- 175
  { [=[#5]=], [=[]=], function() return #5 end }, -- 176
  { [=[xpcall(function() error("a", 0) end, function(m) return "handled " .. m end)]=], [=[]=], function() return xpcall(function() error("a", 0) end, function(m) return "handled " .. m end) end }, -- 177
  { [=[assert(false)]=], [=[]=], function() return assert(false) end }, -- 178
  { [=[assert(false, "message")]=], [=[]=], function() return assert(false, "message") end }, -- 179
  { [=[assert(nil, { 1 })]=], [=[]=], function() return assert(nil, { 1 }) end }, -- 180
  { [=[assert(1, 2, 3)]=], [=[]=], function() return assert(1, 2, 3) end }, -- 181
  { [=[setmetatable({}, { __index = function(t, k) return k .. "!" end }).abc]=], [=[]=], function() return setmetatable({}, { __index = function(t, k) return k .. "!" end }).abc end }, -- 182
  { [=[setmetatable({}, { __call = function(t, a) return a + 1 end })(4)]=], [=[]=], function() return setmetatable({}, { __call = function(t, a) return a + 1 end })(4) end }, -- 183
  { [=[tostring(setmetatable({}, { __tostring = function() return "T" end }))]=], [=[]=], function() return tostring(setmetatable({}, { __tostring = function() return "T" end })) end }, -- 184
  { [=[getmetatable("x").__index == string]=], [=[]=], function() return getmetatable("x").__index == string end }, -- 185
  { [=[(function() local co = coroutine.create(function(a) local b = coroutine.yield(a + 1) return b * 2 end) return { coroutine.resume(co, 1) }, { coroutine.resume(co, 5) }, { coroutine.resume(co) }, coroutine.status(co) end)()]=], [=[]=], function() return (function() local co = coroutine.create(function(a) local b = coroutine.yield(a + 1) return b * 2 end) return { coroutine.resume(co, 1) }, { coroutine.resume(co, 5) }, { coroutine.resume(co) }, coroutine.status(co) end)() end }, -- 186
  { [=[coroutine.wrap(function() error("inside", 0) end)()]=], [=[]=], function() return coroutine.wrap(function() error("inside", 0) end)() end }, -- 187
  { [=[coroutine.isyieldable()]=], [=[]=], function() return coroutine.isyieldable() end }, -- 188
  { [=[(function() goto done ::done:: return "goto" end)()]=], [=[]=], function() return (function() goto done ::done:: return "goto" end)() end }, -- 189
  { [=[(function(...) return select("#", ...), ... end)(1, nil, nil)]=], [=[]=], function() return (function(...) return select("#", ...), ... end)(1, nil, nil) end }, -- 190
}
probeCases.json = {
  { [=[jarray()]=], [=[]=], function() return jarray() end }, -- 193
  { [=[jobject()]=], [=[]=], function() return jobject() end }, -- 194
  { [=[sb.printJson(jarray())]=], [=[]=], function() return sb.printJson(jarray()) end }, -- 195
  { [=[sb.printJson(jobject())]=], [=[]=], function() return sb.printJson(jobject()) end }, -- 196
  { [=[sb.printJson({})]=], [=[]=], function() return sb.printJson({}) end }, -- 197
  { [=[sb.printJson(nil)]=], [=[]=], function() return sb.printJson(nil) end }, -- 198
  { [=[sb.printJson(1)]=], [=[]=], function() return sb.printJson(1) end }, -- 199
  { [=[sb.printJson(1.0)]=], [=[]=], function() return sb.printJson(1.0) end }, -- 200
  { [=[sb.printJson(1.5)]=], [=[]=], function() return sb.printJson(1.5) end }, -- 201
  { [=[sb.printJson(0.1)]=], [=[]=], function() return sb.printJson(0.1) end }, -- 202
  { [=[sb.printJson(1e20)]=], [=[]=], function() return sb.printJson(1e20) end }, -- 203
  { [=[sb.printJson(1/3)]=], [=[]=], function() return sb.printJson(1/3) end }, -- 204
  { [=[sb.printJson(-0.0)]=], [=[]=], function() return sb.printJson(-0.0) end }, -- 205
  { [=[sb.printJson(1/0)]=], [=[]=], function() return sb.printJson(1/0) end }, -- 206
  { [=[sb.printJson(0/0)]=], [=[]=], function() return sb.printJson(0/0) end }, -- 207
  { [=[sb.printJson(true)]=], [=[]=], function() return sb.printJson(true) end }, -- 208
  { [=[sb.printJson("a\"b\n\t\\/é\1")]=], [=[]=], function() return sb.printJson("a\"b\n\t\\/é\1") end }, -- 209
  { [=[sb.printJson({ 1, 2, 3 })]=], [=[]=], function() return sb.printJson({ 1, 2, 3 }) end }, -- 210
  { [=[sb.printJson({ 1, nil, 3 })]=], [=[]=], function() return sb.printJson({ 1, nil, 3 }) end }, -- 211
  { [=[sb.printJson({ [1] = "a", [3] = "c" })]=], [=[]=], function() return sb.printJson({ [1] = "a", [3] = "c" }) end }, -- 212
  { [=[sb.printJson({ [2] = "b" })]=], [=[]=], function() return sb.printJson({ [2] = "b" }) end }, -- 213
  { [=[sb.printJson({ ["1"] = "a", ["2"] = "b" })]=], [=[]=], function() return sb.printJson({ ["1"] = "a", ["2"] = "b" }) end }, -- 214
  { [=[sb.printJson({ [1.5] = "a" })]=], [=[]=], function() return sb.printJson({ [1.5] = "a" }) end }, -- 215
  { [=[sb.printJson({ [true] = "a" })]=], [=[]=], function() return sb.printJson({ [true] = "a" }) end }, -- 216
  { [=[sb.printJson({ a = 1 })]=], [=[]=], function() return sb.printJson({ a = 1 }) end }, -- 217
  { [=[sb.printJson({ 1, 2, x = 3 })]=], [=[]=], function() return sb.printJson({ 1, 2, x = 3 }) end }, -- 218
  { [=[sb.printJson({ a = { b = { 1, { c = "d" } } } }, 2)]=], [=[]=], function() return sb.printJson({ a = { b = { 1, { c = "d" } } } }, 2) end }, -- 219
  { [=[sb.printJson({ a = 1 }, 1)]=], [=[]=], function() return sb.printJson({ a = 1 }, 1) end }, -- 220
  { [=[sb.printJson({ a = 1 }, 0)]=], [=[]=], function() return sb.printJson({ a = 1 }, 0) end }, -- 221
  { [=[sb.printJson({ 1, 2 }, 2)]=], [=[]=], function() return sb.printJson({ 1, 2 }, 2) end }, -- 222
  { [=[sb.printJson(function() end)]=], [=[]=], function() return sb.printJson(function() end) end }, -- 223
  { [=[sb.printJson({ f = function() end })]=], [=[]=], function() return sb.printJson({ f = function() end }) end }, -- 224
  { [=[sb.printJson((function() local a = jarray() a[1] = 5 a[3] = 7 return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jarray() a[1] = 5 a[3] = 7 return a end)()) end }, -- 225
  { [=[sb.printJson((function() local a = jarray() a[2] = nil return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jarray() a[2] = nil return a end)()) end }, -- 226
  { [=[sb.printJson((function() local a = jobject() a.x = nil return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jobject() a.x = nil return a end)()) end }, -- 227
  { [=[sb.printJson((function() local a = jobject() a.x = 1 a.x = nil return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jobject() a.x = 1 a.x = nil return a end)()) end }, -- 228
  { [=[sb.printJson((function() local a = jobject() a[1] = 1 return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jobject() a[1] = 1 return a end)()) end }, -- 229
  { [=[sb.printJson((function() local a = jarray() a.x = 1 return a end)())]=], [=[]=], function() return sb.printJson((function() local a = jarray() a.x = 1 return a end)()) end }, -- 230
  { [=[jsize({ 1, 2, 3 })]=], [=[]=], function() return jsize({ 1, 2, 3 }) end }, -- 231
  { [=[jsize({ a = 1, b = 2 })]=], [=[]=], function() return jsize({ a = 1, b = 2 }) end }, -- 232
  { [=[jsize(jarray())]=], [=[]=], function() return jsize(jarray()) end }, -- 233
  { [=[(function() local a = jarray() a[3] = nil return jsize(a) end)()]=], [=[]=], function() return (function() local a = jarray() a[3] = nil return jsize(a) end)() end }, -- 234
  { [=[(function() local a = jarray() jresize(a, 4) return jsize(a), sb.printJson(a) end)()]=], [=[]=], function() return (function() local a = jarray() jresize(a, 4) return jsize(a), sb.printJson(a) end)() end }, -- 235
  { [=[(function() local a = { 1, 2, 3 } jresize(a, 1) return jsize(a), sb.printJson(a) end)()]=], [=[]=], function() return (function() local a = { 1, 2, 3 } jresize(a, 1) return jsize(a), sb.printJson(a) end)() end }, -- 236
  { [=[(function() local a = jobject() a.x = 1 jremove(a, "x") return sb.printJson(a), jsize(a) end)()]=], [=[]=], function() return (function() local a = jobject() a.x = 1 jremove(a, "x") return sb.printJson(a), jsize(a) end)() end }, -- 237
  { [=[(function() local a = jobject() a.x = nil jremove(a, "x") return sb.printJson(a), jsize(a) end)()]=], [=[]=], function() return (function() local a = jobject() a.x = nil jremove(a, "x") return sb.printJson(a), jsize(a) end)() end }, -- 238
  { [=[(function() local a = jarray() a[1] = 1 a[2] = 2 jremove(a, 1) return sb.printJson(a), jsize(a) end)()]=], [=[]=], function() return (function() local a = jarray() a[1] = 1 a[2] = 2 jremove(a, 1) return sb.printJson(a), jsize(a) end)() end }, -- 239
  { [=[sb.jsonMerge({ a = 1, b = { c = 2 } }, { b = { d = 3 } })]=], [=[]=], function() return sb.jsonMerge({ a = 1, b = { c = 2 } }, { b = { d = 3 } }) end }, -- 240
  { [=[sb.jsonMerge({ a = 1 }, nil)]=], [=[]=], function() return sb.jsonMerge({ a = 1 }, nil) end }, -- 241
  { [=[sb.jsonMerge(nil, { a = 1 })]=], [=[]=], function() return sb.jsonMerge(nil, { a = 1 }) end }, -- 242
  { [=[sb.jsonMerge({ 1, 2, 3 }, { 9 })]=], [=[]=], function() return sb.jsonMerge({ 1, 2, 3 }, { 9 }) end }, -- 243
  { [=[sb.jsonMerge({ a = { 1, 2 } }, { a = { 3 } })]=], [=[]=], function() return sb.jsonMerge({ a = { 1, 2 } }, { a = { 3 } }) end }, -- 244
  { [=[sb.jsonMerge({ a = 1 }, 5)]=], [=[]=], function() return sb.jsonMerge({ a = 1 }, 5) end }, -- 245
  { [=[sb.jsonMerge(1, 2.5)]=], [=[]=], function() return sb.jsonMerge(1, 2.5) end }, -- 246
  { [=[sb.printJson(sb.jsonMerge({ a = 1, b = 2 }, (function() local o = jobject() o.a = nil return o end)()))]=], [=[]=], function() return sb.printJson(sb.jsonMerge({ a = 1, b = 2 }, (function() local o = jobject() o.a = nil return o end)())) end }, -- 247
  { [=[sb.jsonQuery({ a = { b = { 10, 20 } } }, "a.b[1]", "d")]=], [=[]=], function() return sb.jsonQuery({ a = { b = { 10, 20 } } }, "a.b[1]", "d") end }, -- 248
  { [=[sb.jsonQuery({ a = { b = { 10, 20 } } }, "a.b[7]", "d")]=], [=[]=], function() return sb.jsonQuery({ a = { b = { 10, 20 } } }, "a.b[7]", "d") end }, -- 249
  { [=[sb.jsonQuery({ a = 1 }, "a.b.c", "d")]=], [=[]=], function() return sb.jsonQuery({ a = 1 }, "a.b.c", "d") end }, -- 250
  { [=[sb.jsonQuery({ a = 1 }, "x")]=], [=[]=], function() return sb.jsonQuery({ a = 1 }, "x") end }, -- 251
  { [=[sb.jsonQuery({ a = 1 }, "", 5)]=], [=[]=], function() return sb.jsonQuery({ a = 1 }, "", 5) end }, -- 252
  { [=[sb.jsonQuery({ a = 1 }, "a[", 5)]=], [=[]=], function() return sb.jsonQuery({ a = 1 }, "a[", 5) end }, -- 253
  { [=[sb.jsonQuery(nil, "a", 5)]=], [=[]=], function() return sb.jsonQuery(nil, "a", 5) end }, -- 254
}
probeCases.sb = {
  { [=[sb.print("x")]=], [=[]=], function() return sb.print("x") end }, -- 257
  { [=[sb.print(1)]=], [=[]=], function() return sb.print(1) end }, -- 258
  { [=[sb.print(1.0)]=], [=[]=], function() return sb.print(1.0) end }, -- 259
  { [=[sb.print(1.5)]=], [=[]=], function() return sb.print(1.5) end }, -- 260
  { [=[sb.print(0.1)]=], [=[]=], function() return sb.print(0.1) end }, -- 261
  { [=[sb.print(1e20)]=], [=[]=], function() return sb.print(1e20) end }, -- 262
  { [=[sb.print(1/3)]=], [=[]=], function() return sb.print(1/3) end }, -- 263
  { [=[sb.print(100000)]=], [=[]=], function() return sb.print(100000) end }, -- 264
  { [=[sb.print(1234567.0)]=], [=[]=], function() return sb.print(1234567.0) end }, -- 265
  { [=[sb.print(nil)]=], [=[]=], function() return sb.print(nil) end }, -- 266
  { [=[sb.print(true)]=], [=[]=], function() return sb.print(true) end }, -- 267
  { [=[sb.print({})]=], [=[]=], function() return sb.print({}) end }, -- 268
  { [=[sb.print({ 1, 2 })]=], [=[]=], function() return sb.print({ 1, 2 }) end }, -- 269
  { [=[sb.print({ a = 1 })]=], [=[]=], function() return sb.print({ a = 1 }) end }, -- 270
  { [=[sb.print({ a = { b = "c" } })]=], [=[]=], function() return sb.print({ a = { b = "c" } }) end }, -- 271
  { [=[sb.print(1/0)]=], [=[]=], function() return sb.print(1/0) end }, -- 272
  { [=[sb.print(0/0)]=], [=[]=], function() return sb.print(0/0) end }, -- 273
  { [=[sb.replaceTags("<a> and <b>", { a = "1", b = "2" })]=], [=[]=], function() return sb.replaceTags("<a> and <b>", { a = "1", b = "2" }) end }, -- 274
  { [=[sb.replaceTags("<a> and <c>", { a = "1" })]=], [=[]=], function() return sb.replaceTags("<a> and <c>", { a = "1" }) end }, -- 275
  { [=[sb.replaceTags("<a", { a = "1" })]=], [=[]=], function() return sb.replaceTags("<a", { a = "1" }) end }, -- 276
  { [=[sb.replaceTags("<a>", { a = 1 })]=], [=[]=], function() return sb.replaceTags("<a>", { a = 1 }) end }, -- 277
  { [=[sb.replaceTags("<a>", { a = 1.5 })]=], [=[]=], function() return sb.replaceTags("<a>", { a = 1.5 }) end }, -- 278
  { [=[sb.replaceTags("<a>", { a = true })]=], [=[]=], function() return sb.replaceTags("<a>", { a = true }) end }, -- 279
  { [=[sb.replaceTags("<a>", {})]=], [=[]=], function() return sb.replaceTags("<a>", {}) end }, -- 280
  { [=[sb.replaceTags("<a><a>", { a = "<b>", b = "x" })]=], [=[]=], function() return sb.replaceTags("<a><a>", { a = "<b>", b = "x" }) end }, -- 281
  { [=[sb.interpolateSinEase(0.25, 0, 10)]=], [=[]=], function() return sb.interpolateSinEase(0.25, 0, 10) end }, -- 282
  { [=[sb.interpolateSinEase(0, 3, 10)]=], [=[]=], function() return sb.interpolateSinEase(0, 3, 10) end }, -- 283
  { [=[sb.interpolateSinEase(1, 3, 10)]=], [=[]=], function() return sb.interpolateSinEase(1, 3, 10) end }, -- 284
  { [=[sb.interpolateSinEase(2, 3, 10)]=], [=[]=], function() return sb.interpolateSinEase(2, 3, 10) end }, -- 285
  { [=[sb.interpolateSinEase(0.5, { 0, 1 }, { 10, 20 })]=], [=[]=], function() return sb.interpolateSinEase(0.5, { 0, 1 }, { 10, 20 }) end }, -- 286
  { [=[sb.staticRandomI32(1)]=], [=[]=], function() return sb.staticRandomI32(1) end }, -- 287
  { [=[sb.staticRandomI32(1.0)]=], [=[]=], function() return sb.staticRandomI32(1.0) end }, -- 288
  { [=[sb.staticRandomI32(1.5)]=], [=[]=], function() return sb.staticRandomI32(1.5) end }, -- 289
  { [=[sb.staticRandomI32("a")]=], [=[]=], function() return sb.staticRandomI32("a") end }, -- 290
  { [=[sb.staticRandomI32(true)]=], [=[]=], function() return sb.staticRandomI32(true) end }, -- 291
  { [=[sb.staticRandomI32()]=], [=[]=], function() return sb.staticRandomI32() end }, -- 292
  { [=[sb.staticRandomI32(1, "a", 2.5, false)]=], [=[]=], function() return sb.staticRandomI32(1, "a", 2.5, false) end }, -- 293
  { [=[sb.staticRandomI32(-1)]=], [=[]=], function() return sb.staticRandomI32(-1) end }, -- 294
  { [=[sb.staticRandomI32(nil)]=], [=[]=], function() return sb.staticRandomI32(nil) end }, -- 295
  { [=[sb.staticRandomI32({})]=], [=[]=], function() return sb.staticRandomI32({}) end }, -- 296
  { [=[sb.staticRandomI32(math.maxinteger)]=], [=[]=], function() return sb.staticRandomI32(math.maxinteger) end }, -- 297
  { [=[sb.staticRandomI32("ünï")]=], [=[]=], function() return sb.staticRandomI32("ünï") end }, -- 298
  { [=[sb.staticRandomI32Range(1, 10, "x")]=], [=[]=], function() return sb.staticRandomI32Range(1, 10, "x") end }, -- 299
  { [=[sb.staticRandomI32Range(1, 10, 5, "y")]=], [=[]=], function() return sb.staticRandomI32Range(1, 10, 5, "y") end }, -- 300
  { [=[sb.staticRandomI32Range(5, 5, 1)]=], [=[]=], function() return sb.staticRandomI32Range(5, 5, 1) end }, -- 301
  { [=[sb.staticRandomI32Range(10, 1, 1)]=], [=[]=], function() return sb.staticRandomI32Range(10, 1, 1) end }, -- 302
  { [=[sb.staticRandomI32Range(-10, 10, 77)]=], [=[]=], function() return sb.staticRandomI32Range(-10, 10, 77) end }, -- 303
  { [=[sb.staticRandomI32Range(1.0, 10.0, 5)]=], [=[]=], function() return sb.staticRandomI32Range(1.0, 10.0, 5) end }, -- 304
  { [=[sb.staticRandomI32Range(1.5, 10, 5)]=], [=[]=], function() return sb.staticRandomI32Range(1.5, 10, 5) end }, -- 305
  { [=[sb.staticRandomDouble(1)]=], [=[]=], function() return sb.staticRandomDouble(1) end }, -- 306
  { [=[sb.staticRandomDouble("a", 2)]=], [=[]=], function() return sb.staticRandomDouble("a", 2) end }, -- 307
  { [=[sb.staticRandomDoubleRange(1, 2, "x")]=], [=[]=], function() return sb.staticRandomDoubleRange(1, 2, "x") end }, -- 308
  { [=[sb.staticRandomDoubleRange(2, 1, "x")]=], [=[]=], function() return sb.staticRandomDoubleRange(2, 1, "x") end }, -- 309
  { [=[sb.staticRandomDoubleRange(-1.5, 1.5, 3, 4)]=], [=[]=], function() return sb.staticRandomDoubleRange(-1.5, 1.5, 3, 4) end }, -- 310
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randu32(), r:randi32(), r:randu64(), r:randi64() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randu32(), r:randi32(), r:randu64(), r:randi64() end)() end }, -- 311
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randf(), r:randf(1, 5), r:randf(5, 1), r:randd(), r:randd(-2, 2) end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randf(), r:randf(1, 5), r:randf(5, 1), r:randd(), r:randd(-2, 2) end)() end }, -- 312
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randf(3), r:randd(3) end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randf(3), r:randd(3) end)() end }, -- 313
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randInt(10), r:randInt(5, 9), r:randInt(-5, 5), r:randUInt(10), r:randUInt(5, 9) end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randInt(10), r:randInt(5, 9), r:randInt(-5, 5), r:randUInt(10), r:randUInt(5, 9) end)() end }, -- 314
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randInt(9, 5) end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randInt(9, 5) end)() end }, -- 315
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randInt(-3) end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randInt(-3) end)() end }, -- 316
  { [=[(function() local r = sb.makeRandomSource(1234) return r:randInt(0), r:randb(), r:randb(), r:randb() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1234) return r:randInt(0), r:randb(), r:randb(), r:randb() end)() end }, -- 317
  { [=[(function() local r = sb.makeRandomSource(0) return r:randu32(), r:randf() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(0) return r:randu32(), r:randf() end)() end }, -- 318
  { [=[(function() local r = sb.makeRandomSource(-1) return r:randu32(), r:randf() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(-1) return r:randu32(), r:randf() end)() end }, -- 319
  { [=[(function() local r = sb.makeRandomSource(5.0) return r:randu32() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(5.0) return r:randu32() end)() end }, -- 320
  { [=[(function() local r = sb.makeRandomSource(5.7) return r:randu32() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(5.7) return r:randu32() end)() end }, -- 321
  { [=[(function() local r = sb.makeRandomSource(1e18) return r:randu32() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(1e18) return r:randu32() end)() end }, -- 322
  { [=[(function() local r = sb.makeRandomSource(7) r:addEntropy(3) local a = r:randu32() r:init(7) return a, r:randu32() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(7) r:addEntropy(3) local a = r:randu32() r:init(7) return a, r:randu32() end)() end }, -- 323
  { [=[(function() local r = sb.makeRandomSource(7) return r:nothing() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource(7) return r:nothing() end)() end }, -- 324
  { [=[(function() local r = sb.makeRandomSource("7") return r:randu32() end)()]=], [=[]=], function() return (function() local r = sb.makeRandomSource("7") return r:randu32() end)() end }, -- 325
  { [=[sb.makeRandomSource():randf()]=], [=[~]=], function() return sb.makeRandomSource():randf() end }, -- 326
  { [=[(function() local p = sb.makePerlinSource({ seed = 5, type = "perlin", frequency = 0.1, amplitude = 2, bias = 0.5 }) return p:get(1), p:get(1, 2), p:get(1, 2, 3), p:get(1000.5, -20) end)()]=], [=[]=], function() return (function() local p = sb.makePerlinSource({ seed = 5, type = "perlin", frequency = 0.1, amplitude = 2, bias = 0.5 }) return p:get(1), p:get(1, 2), p:get(1, 2, 3), p:get(1000.5, -20) end)() end }, -- 327
  { [=[(function() local p = sb.makePerlinSource({ seed = 5, type = "ridgedMulti", octaves = 3, alpha = 2, beta = 2, frequency = 0.1, amplitude = 1, offset = 2, gain = 1.5 }) return p:get(1), p:get(1, 2), p:get(3, 4, 5) end)()]=], [=[]=], function() return (function() local p = sb.makePerlinSource({ seed = 5, type = "ridgedMulti", octaves = 3, alpha = 2, beta = 2, frequency = 0.1, amplitude = 1, offset = 2, gain = 1.5 }) return p:get(1), p:get(1, 2), p:get(3, 4, 5) end)() end }, -- 328
  { [=[(function() local p = sb.makePerlinSource({ seed = 5, type = "billow", octaves = 2, frequency = 0.1, amplitude = 1 }) return p:get(1), p:get(1, 2) end)()]=], [=[]=], function() return (function() local p = sb.makePerlinSource({ seed = 5, type = "billow", octaves = 2, frequency = 0.1, amplitude = 1 }) return p:get(1), p:get(1, 2) end)() end }, -- 329
  { [=[sb.makePerlinSource({ type = "perlin" }):get(1.5)]=], [=[~]=], function() return sb.makePerlinSource({ type = "perlin" }):get(1.5) end }, -- 330
  { [=[sb.makePerlinSource({ type = "nonsense" })]=], [=[]=], function() return sb.makePerlinSource({ type = "nonsense" }) end }, -- 331
  { [=[sb.makePerlinSource({})]=], [=[]=], function() return sb.makePerlinSource({}) end }, -- 332
  { [=[sb.nrand()]=], [=[~]=], function() return sb.nrand() end }, -- 333
  { [=[sb.nrand(2, 10)]=], [=[~]=], function() return sb.nrand(2, 10) end }, -- 334
  { [=[sb.nrand(0, 4)]=], [=[]=], function() return sb.nrand(0, 4) end }, -- 335
  { [=[sb.makeUuid()]=], [=[~]=], function() return sb.makeUuid() end }, -- 336
  { [=[#sb.makeUuid()]=], [=[]=], function() return #sb.makeUuid() end }, -- 337
  { [=[sb.logInfo()]=], [=[]=], function() return sb.logInfo() end }, -- 338
  { [=[sb.logInfo("a %d", 1)]=], [=[]=], function() return sb.logInfo("a %d", 1) end }, -- 339
  { [=[sb.logInfo("a %")]=], [=[]=], function() return sb.logInfo("a %") end }, -- 340
  { [=[sb.logInfo("probe %s %%", { a = 1 })]=], [=[]=], function() return sb.logInfo("probe %s %%", { a = 1 }) end }, -- 341
  { [=[sb.setLogMap("a", "b %s", 1)]=], [=[]=], function() return sb.setLogMap("a", "b %s", 1) end }, -- 342
}
probeCases.root = {
  { [=[root.assetJson("/player.config:defaultBlueprints") ~= nil]=], [=[]=], function() return root.assetJson("/player.config:defaultBlueprints") ~= nil end }, -- 345
  { [=[root.assetJson("/default_movement.config")]=], [=[]=], function() return root.assetJson("/default_movement.config") end }, -- 346
  { [=[root.assetJson("/default_actor_movement.config")]=], [=[]=], function() return root.assetJson("/default_actor_movement.config") end }, -- 347
  { [=[root.assetJson("/currencies.config")]=], [=[]=], function() return root.assetJson("/currencies.config") end }, -- 348
  { [=[root.assetJson("/hunger.config")]=], [=[]=], function() return root.assetJson("/hunger.config") end }, -- 349
  { [=[root.assetJson("/leveling/leveling.functions") ~= nil]=], [=[]=], function() return root.assetJson("/leveling/leveling.functions") ~= nil end }, -- 350
  { [=[root.assetJson("/player.config:nothing")]=], [=[]=], function() return root.assetJson("/player.config:nothing") end }, -- 351
  { [=[root.assetJson("/nothing.config")]=], [=[]=], function() return root.assetJson("/nothing.config") end }, -- 352
  { [=[root.assetJson("player.config")]=], [=[]=], function() return root.assetJson("player.config") end }, -- 353
  { [=[root.assetJson("/PLAYER.CONFIG") ~= nil]=], [=[]=], function() return root.assetJson("/PLAYER.CONFIG") ~= nil end }, -- 354
  { [=[root.assetJson("")]=], [=[]=], function() return root.assetJson("") end }, -- 355
  { [=[root.assetJson("/default_movement.config:mass")]=], [=[]=], function() return root.assetJson("/default_movement.config:mass") end }, -- 356
  { [=[root.assetJson("/default_movement.config:standingPoly[0]")]=], [=[]=], function() return root.assetJson("/default_movement.config:standingPoly[0]") end }, -- 357
  { [=[root.assetJson("/humanoid.config:bodyFullbright")]=], [=[]=], function() return root.assetJson("/humanoid.config:bodyFullbright") end }, -- 358
  { [=[sb.printJson(root.assetJson("/farming.config"))]=], [=[]=], function() return sb.printJson(root.assetJson("/farming.config")) end }, -- 359
  { [=[root.itemConfig("ironbar")]=], [=[]=], function() return root.itemConfig("ironbar") end }, -- 360
  { [=[root.itemConfig({ name = "ironbar", count = 5, parameters = { a = 1 } })]=], [=[]=], function() return root.itemConfig({ name = "ironbar", count = 5, parameters = { a = 1 } }) end }, -- 361
  { [=[root.itemConfig({ "ironbar", 5 })]=], [=[]=], function() return root.itemConfig({ "ironbar", 5 }) end }, -- 362
  { [=[root.itemConfig("nothing")]=], [=[]=], function() return root.itemConfig("nothing") end }, -- 363
  { [=[root.itemConfig("")]=], [=[]=], function() return root.itemConfig("") end }, -- 364
  { [=[root.itemConfig("ironbar", 3, 5)]=], [=[]=], function() return root.itemConfig("ironbar", 3, 5) end }, -- 365
  { [=[root.itemConfig({ item = "ironbar" })]=], [=[]=], function() return root.itemConfig({ item = "ironbar" }) end }, -- 366
  { [=[root.itemConfig({ name = "commonassaultrifle", parameters = { seed = 7 } }, 3)]=], [=[]=], function() return root.itemConfig({ name = "commonassaultrifle", parameters = { seed = 7 } }, 3) end }, -- 367
  { [=[root.itemConfig({ name = "rarebroadsword", parameters = { seed = 7 } }, 4)]=], [=[]=], function() return root.itemConfig({ name = "rarebroadsword", parameters = { seed = 7 } }, 4) end }, -- 368
  { [=[root.itemConfig({ name = "uncommonstaff", parameters = { seed = 7 } }, 4)]=], [=[]=], function() return root.itemConfig({ name = "uncommonstaff", parameters = { seed = 7 } }, 4) end }, -- 369
  { [=[root.itemConfig({ name = "raregrenadelauncher", parameters = { seed = 11 } }, 6)]=], [=[]=], function() return root.itemConfig({ name = "raregrenadelauncher", parameters = { seed = 11 } }, 6) end }, -- 370
  { [=[root.itemConfig({ name = "rarestaff", parameters = { seed = 7 } }, 4)]=], [=[]=], function() return root.itemConfig({ name = "rarestaff", parameters = { seed = 7 } }, 4) end }, -- 371
  { [=[root.itemConfig({ name = "rarestaff", parameters = { seed = 8 } }, 1)]=], [=[]=], function() return root.itemConfig({ name = "rarestaff", parameters = { seed = 8 } }, 1) end }, -- 372
  { [=[root.itemConfig({ name = "rarestaff", parameters = { seed = 9 } }, 6)]=], [=[]=], function() return root.itemConfig({ name = "rarestaff", parameters = { seed = 9 } }, 6) end }, -- 373
  { [=[root.itemConfig({ name = "rarewand", parameters = { seed = 7 } }, 4)]=], [=[]=], function() return root.itemConfig({ name = "rarewand", parameters = { seed = 7 } }, 4) end }, -- 374
  { [=[root.itemConfig({ name = "rarewand", parameters = { seed = 12 } }, 1)]=], [=[]=], function() return root.itemConfig({ name = "rarewand", parameters = { seed = 12 } }, 1) end }, -- 375
  { [=[root.itemConfig({ name = "uncommonwand", parameters = { seed = 5 } }, 3)]=], [=[]=], function() return root.itemConfig({ name = "uncommonwand", parameters = { seed = 5 } }, 3) end }, -- 376
  { [=[root.itemConfig({ name = "commonstaff", parameters = { seed = 5 } }, 3)]=], [=[]=], function() return root.itemConfig({ name = "commonstaff", parameters = { seed = 5 } }, 3) end }, -- 377
  { [=[root.itemConfig({ name = "rarestaff", parameters = { seed = 7 } })]=], [=[]=], function() return root.itemConfig({ name = "rarestaff", parameters = { seed = 7 } }) end }, -- 378
  { [=[root.createItem({ name = "rarestaff", parameters = { seed = 7 } })]=], [=[]=], function() return root.createItem({ name = "rarestaff", parameters = { seed = 7 } }) end }, -- 379
  { [=[root.createItem({ name = "rarestaff", parameters = { seed = 7 } }, 4, 9)]=], [=[]=], function() return root.createItem({ name = "rarestaff", parameters = { seed = 7 } }, 4, 9) end }, -- 380
  { [=[root.createItem("rarestaff").name]=], [=[]=], function() return root.createItem("rarestaff").name end }, -- 381
  { [=[root.itemConfig({ name = "npcpetcapturepod" })]=], [=[]=], function() return root.itemConfig({ name = "npcpetcapturepod" }) end }, -- 382
  { [=[root.itemConfig("money")]=], [=[]=], function() return root.itemConfig("money") end }, -- 383
  { [=[root.itemConfig("dirtmaterial")]=], [=[]=], function() return root.itemConfig("dirtmaterial") end }, -- 384
  { [=[root.itemConfig("torch")]=], [=[]=], function() return root.itemConfig("torch") end }, -- 385
  { [=[root.itemConfig("beamaxe")]=], [=[]=], function() return root.itemConfig("beamaxe") end }, -- 386
  { [=[root.itemConfig("applejuice")]=], [=[]=], function() return root.itemConfig("applejuice") end }, -- 387
  { [=[root.itemConfig("dashtech")]=], [=[]=], function() return root.itemConfig("dashtech") end }, -- 388
  { [=[root.itemConfig("ironbar-recipe")]=], [=[]=], function() return root.itemConfig("ironbar-recipe") end }, -- 389
  { [=[root.itemConfig("human1shirt")]=], [=[]=], function() return root.itemConfig("human1shirt") end }, -- 390
  { [=[root.createItem("ironbar")]=], [=[]=], function() return root.createItem("ironbar") end }, -- 391
  { [=[root.createItem({ name = "ironbar", count = 5 })]=], [=[]=], function() return root.createItem({ name = "ironbar", count = 5 }) end }, -- 392
  { [=[root.createItem({ name = "ironbar", count = 5000 })]=], [=[]=], function() return root.createItem({ name = "ironbar", count = 5000 }) end }, -- 393
  { [=[root.createItem({ name = "ironbar", count = 0 })]=], [=[]=], function() return root.createItem({ name = "ironbar", count = 0 }) end }, -- 394
  { [=[root.createItem({ name = "ironbar", count = -1 })]=], [=[]=], function() return root.createItem({ name = "ironbar", count = -1 }) end }, -- 395
  { [=[root.createItem({ "ironbar", 7, { x = 1 } })]=], [=[]=], function() return root.createItem({ "ironbar", 7, { x = 1 } }) end }, -- 396
  { [=[root.createItem("nothing")]=], [=[]=], function() return root.createItem("nothing") end }, -- 397
  { [=[root.createItem({ name = "commonassaultrifle", parameters = { seed = 7 } }, 3)]=], [=[]=], function() return root.createItem({ name = "commonassaultrifle", parameters = { seed = 7 } }, 3) end }, -- 398
  { [=[root.createItem("commonassaultrifle", 3, 7)]=], [=[]=], function() return root.createItem("commonassaultrifle", 3, 7) end }, -- 399
  { [=[root.createItem("rarebroadsword", 4, 8)]=], [=[]=], function() return root.createItem("rarebroadsword", 4, 8) end }, -- 400
  { [=[root.createItem("uncommonspear", 2.5, 9)]=], [=[]=], function() return root.createItem("uncommonspear", 2.5, 9) end }, -- 401
  { [=[root.createItem("commondagger", 1, 123456789)]=], [=[]=], function() return root.createItem("commondagger", 1, 123456789) end }, -- 402
  { [=[root.createItem("raresniperrifle", 6, 10)]=], [=[]=], function() return root.createItem("raresniperrifle", 6, 10) end }, -- 403
  { [=[root.createItem("uncommonrocketlauncher", 6, 11)]=], [=[]=], function() return root.createItem("uncommonrocketlauncher", 6, 11) end }, -- 404
  { [=[root.createItem("commonfiststaff", 6, 12)]=], [=[]=], function() return root.createItem("commonfiststaff", 6, 12) end }, -- 405
  { [=[root.createItem("commonwand", 5, 13)]=], [=[]=], function() return root.createItem("commonwand", 5, 13) end }, -- 406
  { [=[root.createItem("luaprobeitem")]=], [=[]=], function() return root.createItem("luaprobeitem") end }, -- 407
  { [=[root.createItem({ name = "luaprobeitem", parameters = { probe = { 1, 1.5, "x" } } }, 3, 9)]=], [=[]=], function() return root.createItem({ name = "luaprobeitem", parameters = { probe = { 1, 1.5, "x" } } }, 3, 9) end }, -- 408
  { [=[root.itemConfig({ name = "luaprobeitem", parameters = { probe = 1 } }, 2.5, 9)]=], [=[]=], function() return root.itemConfig({ name = "luaprobeitem", parameters = { probe = 1 } }, 2.5, 9) end }, -- 409
  { [=[root.itemType("ironbar")]=], [=[]=], function() return root.itemType("ironbar") end }, -- 410
  { [=[root.itemType("dirtmaterial")]=], [=[]=], function() return root.itemType("dirtmaterial") end }, -- 411
  { [=[root.itemType("torch")]=], [=[]=], function() return root.itemType("torch") end }, -- 412
  { [=[root.itemType("beamaxe")]=], [=[]=], function() return root.itemType("beamaxe") end }, -- 413
  { [=[root.itemType("applejuice")]=], [=[]=], function() return root.itemType("applejuice") end }, -- 414
  { [=[root.itemType("nothing")]=], [=[]=], function() return root.itemType("nothing") end }, -- 415
  { [=[root.itemType("money")]=], [=[]=], function() return root.itemType("money") end }, -- 416
  { [=[root.itemTags("commonassaultrifle")]=], [=[]=], function() return root.itemTags("commonassaultrifle") end }, -- 417
  { [=[root.itemTags("ironbar")]=], [=[]=], function() return root.itemTags("ironbar") end }, -- 418
  { [=[root.itemTags("nothing")]=], [=[]=], function() return root.itemTags("nothing") end }, -- 419
  { [=[root.itemHasTag("commonassaultrifle", "weapon")]=], [=[]=], function() return root.itemHasTag("commonassaultrifle", "weapon") end }, -- 420
  { [=[root.itemHasTag("ironbar", "reagent")]=], [=[]=], function() return root.itemHasTag("ironbar", "reagent") end }, -- 421
  { [=[root.itemHasTag("nothing", "x")]=], [=[]=], function() return root.itemHasTag("nothing", "x") end }, -- 422
  { [=[root.recipesForItem("ironbar")]=], [=[]=], function() return root.recipesForItem("ironbar") end }, -- 423
  { [=[root.recipesForItem("torch")]=], [=[]=], function() return root.recipesForItem("torch") end }, -- 424
  { [=[root.recipesForItem("nothing")]=], [=[]=], function() return root.recipesForItem("nothing") end }, -- 425
  { [=[root.itemDescriptorsMatch("ironbar", { name = "ironbar", count = 5 })]=], [=[]=], function() return root.itemDescriptorsMatch("ironbar", { name = "ironbar", count = 5 }) end }, -- 426
  { [=[root.itemDescriptorsMatch("ironbar", { name = "ironbar", count = 5 }, true)]=], [=[]=], function() return root.itemDescriptorsMatch("ironbar", { name = "ironbar", count = 5 }, true) end }, -- 427
  { [=[root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, "ironbar")]=], [=[]=], function() return root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, "ironbar") end }, -- 428
  { [=[root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, "ironbar", true)]=], [=[]=], function() return root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, "ironbar", true) end }, -- 429
  { [=[root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, { name = "ironbar", parameters = { a = 1.0 } }, true)]=], [=[]=], function() return root.itemDescriptorsMatch({ name = "ironbar", parameters = { a = 1 } }, { name = "ironbar", parameters = { a = 1.0 } }, true) end }, -- 430
  { [=[root.itemDescriptorsMatch(nil, nil)]=], [=[]=], function() return root.itemDescriptorsMatch(nil, nil) end }, -- 431
  { [=[root.evalFunction("weaponDamageLevelMultiplier", 3)]=], [=[]=], function() return root.evalFunction("weaponDamageLevelMultiplier", 3) end }, -- 432
  { [=[root.evalFunction("weaponDamageLevelMultiplier", 3.5)]=], [=[]=], function() return root.evalFunction("weaponDamageLevelMultiplier", 3.5) end }, -- 433
  { [=[root.evalFunction("weaponDamageLevelMultiplier", -1)]=], [=[]=], function() return root.evalFunction("weaponDamageLevelMultiplier", -1) end }, -- 434
  { [=[root.evalFunction("weaponDamageLevelMultiplier", 100)]=], [=[]=], function() return root.evalFunction("weaponDamageLevelMultiplier", 100) end }, -- 435
  { [=[root.evalFunction("gunDamageLevelMultiplier", 3)]=], [=[]=], function() return root.evalFunction("gunDamageLevelMultiplier", 3) end }, -- 436
  { [=[root.evalFunction("nothing", 3)]=], [=[]=], function() return root.evalFunction("nothing", 3) end }, -- 437
  { [=[root.evalFunction("weaponDamageLevelMultiplier", "3")]=], [=[]=], function() return root.evalFunction("weaponDamageLevelMultiplier", "3") end }, -- 438
  { [=[root.evalFunction2("protection", 10, 20)]=], [=[]=], function() return root.evalFunction2("protection", 10, 20) end }, -- 439
  { [=[root.evalFunction2("nothing", 10, 20)]=], [=[]=], function() return root.evalFunction2("nothing", 10, 20) end }, -- 440
  { [=[root.imageSize("/interface/inventory/x.png")]=], [=[]=], function() return root.imageSize("/interface/inventory/x.png") end }, -- 441
  { [=[root.imageSize("/humanoid/human/malebody.png")]=], [=[]=], function() return root.imageSize("/humanoid/human/malebody.png") end }, -- 442
  { [=[root.imageSize("/humanoid/human/malebody.png:idle.1")]=], [=[]=], function() return root.imageSize("/humanoid/human/malebody.png:idle.1") end }, -- 443
  { [=[root.imageSize("/humanoid/human/malebody.png:idle.1?scale=2")]=], [=[]=], function() return root.imageSize("/humanoid/human/malebody.png:idle.1?scale=2") end }, -- 444
  { [=[root.imageSize("/humanoid/human/malebody.png:idle.1?crop=0;0;10;12")]=], [=[]=], function() return root.imageSize("/humanoid/human/malebody.png:idle.1?crop=0;0;10;12") end }, -- 445
  { [=[root.imageSize("/nothing.png")]=], [=[]=], function() return root.imageSize("/nothing.png") end }, -- 446
  { [=[root.imageSpaces("/objects/wired/light/x.png", { 0, 0 }, 0.1, false)]=], [=[]=], function() return root.imageSpaces("/objects/wired/light/x.png", { 0, 0 }, 0.1, false) end }, -- 447
  { [=[root.imageSpaces("/humanoid/human/malebody.png:idle.1", { 0, 0 }, 0.1, false)]=], [=[]=], function() return root.imageSpaces("/humanoid/human/malebody.png:idle.1", { 0, 0 }, 0.1, false) end }, -- 448
  { [=[root.imageSpaces("/humanoid/human/malebody.png:idle.1", { -20.5, 4 }, 0.5, true)]=], [=[]=], function() return root.imageSpaces("/humanoid/human/malebody.png:idle.1", { -20.5, 4 }, 0.5, true) end }, -- 449
  { [=[root.nonEmptyRegion("/humanoid/human/malebody.png:idle.1")]=], [=[]=], function() return root.nonEmptyRegion("/humanoid/human/malebody.png:idle.1") end }, -- 450
  { [=[root.nonEmptyRegion("/nothing.png")]=], [=[]=], function() return root.nonEmptyRegion("/nothing.png") end }, -- 451
  { [=[root.npcConfig("villager")]=], [=[]=], function() return root.npcConfig("villager") end }, -- 452
  { [=[root.npcConfig("nothing")]=], [=[]=], function() return root.npcConfig("nothing") end }, -- 453
  { [=[root.projectileConfig("bullet-1")]=], [=[]=], function() return root.projectileConfig("bullet-1") end }, -- 454
  { [=[root.projectileConfig("nothing")]=], [=[]=], function() return root.projectileConfig("nothing") end }, -- 455
  { [=[root.projectileGravityMultiplier("bullet-1")]=], [=[]=], function() return root.projectileGravityMultiplier("bullet-1") end }, -- 456
  { [=[root.projectileGravityMultiplier("arrow")]=], [=[]=], function() return root.projectileGravityMultiplier("arrow") end }, -- 457
  { [=[root.projectileGravityMultiplier("nothing")]=], [=[]=], function() return root.projectileGravityMultiplier("nothing") end }, -- 458
  { [=[root.tenantConfig("nothing")]=], [=[]=], function() return root.tenantConfig("nothing") end }, -- 459
  { [=[root.getMatchingTenants({ light = 5, door = 1 })]=], [=[]=], function() return root.getMatchingTenants({ light = 5, door = 1 }) end }, -- 460
  { [=[root.getMatchingTenants({})]=], [=[]=], function() return root.getMatchingTenants({}) end }, -- 461
  { [=[root.getMatchingTenants({ avian = 10, light = 1, door = 1 })]=], [=[]=], function() return root.getMatchingTenants({ avian = 10, light = 1, door = 1 }) end }, -- 462
  { [=[root.liquidStatusEffects(1)]=], [=[]=], function() return root.liquidStatusEffects(1) end }, -- 463
  { [=[root.liquidStatusEffects(2)]=], [=[]=], function() return root.liquidStatusEffects(2) end }, -- 464
  { [=[root.liquidStatusEffects(0)]=], [=[]=], function() return root.liquidStatusEffects(0) end }, -- 465
  { [=[root.liquidStatusEffects(250)]=], [=[]=], function() return root.liquidStatusEffects(250) end }, -- 466
  { [=[root.liquidStatusEffects("water")]=], [=[]=], function() return root.liquidStatusEffects("water") end }, -- 467
  { [=[root.liquidConfig(1)]=], [=[]=], function() return root.liquidConfig(1) end }, -- 468
  { [=[root.liquidConfig("water")]=], [=[]=], function() return root.liquidConfig("water") end }, -- 469
  { [=[root.liquidConfig("nothing")]=], [=[]=], function() return root.liquidConfig("nothing") end }, -- 470
  { [=[root.liquidConfig(0)]=], [=[]=], function() return root.liquidConfig(0) end }, -- 471
  { [=[root.liquidConfig(251)]=], [=[]=], function() return root.liquidConfig(251) end }, -- 472
  { [=[root.liquidName(1)]=], [=[]=], function() return root.liquidName(1) end }, -- 473
  { [=[root.liquidName(0)]=], [=[]=], function() return root.liquidName(0) end }, -- 474
  { [=[root.liquidName(251)]=], [=[]=], function() return root.liquidName(251) end }, -- 475
  { [=[root.liquidId("water")]=], [=[]=], function() return root.liquidId("water") end }, -- 476
  { [=[root.liquidId("nothing")]=], [=[]=], function() return root.liquidId("nothing") end }, -- 477
  { [=[root.generateName("/species/human.namesource:names", 5)]=], [=[]=], function() return root.generateName("/species/human.namesource:names", 5) end }, -- 478
  { [=[root.generateName("/species/human.config:nothing", 5)]=], [=[]=], function() return root.generateName("/species/human.config:nothing", 5) end }, -- 479
  { [=[root.generateName("/species/humannames.config:maleNames", 5)]=], [=[]=], function() return root.generateName("/species/humannames.config:maleNames", 5) end }, -- 480
  { [=[root.generateName("/names/celestial/names.config:names", 5)]=], [=[]=], function() return root.generateName("/names/celestial/names.config:names", 5) end }, -- 481
  { [=[root.questConfig("bootship")]=], [=[]=], function() return root.questConfig("bootship") end }, -- 482
  { [=[root.npcVariant("human", "villager", 1, 5)]=], [=[]=], function() return root.npcVariant("human", "villager", 1, 5) end }, -- 483
  { [=[root.npcVariant("human", "villager", 3.5, 77, { a = 1 })]=], [=[]=], function() return root.npcVariant("human", "villager", 3.5, 77, { a = 1 }) end }, -- 484
  { [=[root.npcVariant("floran", "hunter", 2, 5)]=], [=[]=], function() return root.npcVariant("floran", "hunter", 2, 5) end }, -- 485
  { [=[root.npcVariant("avian", "guard", 2, 1234567)]=], [=[]=], function() return root.npcVariant("avian", "guard", 2, 1234567) end }, -- 486
  { [=[root.npcVariant("nothing", "villager", 1, 5)]=], [=[]=], function() return root.npcVariant("nothing", "villager", 1, 5) end }, -- 487
  { [=[root.npcVariant("human", "nothing", 1, 5)]=], [=[]=], function() return root.npcVariant("human", "nothing", 1, 5) end }, -- 488
  { [=[root.npcPortrait("full", "human", "villager", 1, 5)]=], [=[]=], function() return root.npcPortrait("full", "human", "villager", 1, 5) end }, -- 489
  { [=[root.npcPortrait("head", "glitch", "villager", 1, 9)]=], [=[]=], function() return root.npcPortrait("head", "glitch", "villager", 1, 9) end }, -- 490
  { [=[root.npcPortrait("bust", "novakid", "villager", 1, 9)]=], [=[]=], function() return root.npcPortrait("bust", "novakid", "villager", 1, 9) end }, -- 491
  { [=[root.npcPortrait("nothing", "human", "villager", 1, 5)]=], [=[]=], function() return root.npcPortrait("nothing", "human", "villager", 1, 5) end }, -- 492
  { [=[root.monsterPortrait("poptop")]=], [=[]=], function() return root.monsterPortrait("poptop") end }, -- 493
  { [=[root.monsterPortrait("poptop", { level = 3 })]=], [=[]=], function() return root.monsterPortrait("poptop", { level = 3 }) end }, -- 494
  { [=[root.monsterPortrait("smallbiped") ~= nil]=], [=[]=], function() return root.monsterPortrait("smallbiped") ~= nil end }, -- 495
  { [=[root.monsterPortrait("nothing")]=], [=[]=], function() return root.monsterPortrait("nothing") end }, -- 496
  { [=[root.monsterParameters("poptop", 5)]=], [=[]=], function() return root.monsterParameters("poptop", 5) end }, -- 497
  { [=[root.monsterParameters("smallbiped", 1234)]=], [=[]=], function() return root.monsterParameters("smallbiped", 1234) end }, -- 498
  { [=[root.monsterParameters("nothing", 5)]=], [=[]=], function() return root.monsterParameters("nothing", 5) end }, -- 499
  { [=[root.monsterMovementSettings("poptop", 5)]=], [=[]=], function() return root.monsterMovementSettings("poptop", 5) end }, -- 500
  { [=[root.monsterMovementSettings("smallbiped", 5)]=], [=[]=], function() return root.monsterMovementSettings("smallbiped", 5) end }, -- 501
  { [=[root.monsterMovementSettings("nothing")]=], [=[]=], function() return root.monsterMovementSettings("nothing") end }, -- 502
  { [=[root.monsterSkillParameter("nothing", "x")]=], [=[]=], function() return root.monsterSkillParameter("nothing", "x") end }, -- 503
  { [=[root.isTreasurePool("basicTreasure")]=], [=[]=], function() return root.isTreasurePool("basicTreasure") end }, -- 504
  { [=[root.isTreasurePool("nothing")]=], [=[]=], function() return root.isTreasurePool("nothing") end }, -- 505
  { [=[root.isTreasurePool("")]=], [=[]=], function() return root.isTreasurePool("") end }, -- 506
  { [=[root.createTreasure("basicTreasure", 1, 5)]=], [=[]=], function() return root.createTreasure("basicTreasure", 1, 5) end }, -- 507
  { [=[root.createTreasure("basicTreasure", 5, 77)]=], [=[]=], function() return root.createTreasure("basicTreasure", 5, 77) end }, -- 508
  { [=[root.createTreasure("money", 5, 77)]=], [=[]=], function() return root.createTreasure("money", 5, 77) end }, -- 509
  { [=[root.createTreasure("weapon", 4, 3)]=], [=[]=], function() return root.createTreasure("weapon", 4, 3) end }, -- 510
  { [=[root.createTreasure("poptopTreasure", 2, 9)]=], [=[]=], function() return root.createTreasure("poptopTreasure", 2, 9) end }, -- 511
  { [=[root.createTreasure("nothing", 5, 77)]=], [=[]=], function() return root.createTreasure("nothing", 5, 77) end }, -- 512
  { [=[root.createTreasure("basicChestTreasure", 3.5, 1)]=], [=[]=], function() return root.createTreasure("basicChestTreasure", 3.5, 1) end }, -- 513
  { [=[root.materialMiningSound("dirt")]=], [=[]=], function() return root.materialMiningSound("dirt") end }, -- 514
  { [=[root.materialMiningSound("dirt", "grass")]=], [=[]=], function() return root.materialMiningSound("dirt", "grass") end }, -- 515
  { [=[root.materialMiningSound("cobblestone")]=], [=[]=], function() return root.materialMiningSound("cobblestone") end }, -- 516
  { [=[root.materialMiningSound("nothing")]=], [=[]=], function() return root.materialMiningSound("nothing") end }, -- 517
  { [=[root.materialFootstepSound("dirt")]=], [=[]=], function() return root.materialFootstepSound("dirt") end }, -- 518
  { [=[root.materialFootstepSound("dirt", "snow")]=], [=[]=], function() return root.materialFootstepSound("dirt", "snow") end }, -- 519
  { [=[root.materialFootstepSound("nothing")]=], [=[]=], function() return root.materialFootstepSound("nothing") end }, -- 520
  { [=[root.materialConfig("dirt")]=], [=[]=], function() return root.materialConfig("dirt") end }, -- 521
  { [=[root.materialConfig("metamaterial:door")]=], [=[]=], function() return root.materialConfig("metamaterial:door") end }, -- 522
  { [=[root.materialConfig("nothing")]=], [=[]=], function() return root.materialConfig("nothing") end }, -- 523
  { [=[root.modConfig("grass")]=], [=[]=], function() return root.modConfig("grass") end }, -- 524
  { [=[root.modConfig("copper")]=], [=[]=], function() return root.modConfig("copper") end }, -- 525
  { [=[root.modConfig("nothing")]=], [=[]=], function() return root.modConfig("nothing") end }, -- 526
  { [=[root.materialHealth("dirt")]=], [=[]=], function() return root.materialHealth("dirt") end }, -- 527
  { [=[root.materialHealth("nothing")]=], [=[]=], function() return root.materialHealth("nothing") end }, -- 528
  { [=[root.createBiome("garden", 5, 0, 1) ~= nil]=], [=[]=], function() return root.createBiome("garden", 5, 0, 1) ~= nil end }, -- 529
  { [=[root.createBiome("forest", 5, 0, 1)]=], [=[]=], function() return root.createBiome("forest", 5, 0, 1) end }, -- 530
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 2)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 2) end }, -- 531
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 3)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 3) end }, -- 532
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 4)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 4) end }, -- 533
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 5)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 5) end }, -- 534
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 6)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 6) end }, -- 535
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 7)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 7) end }, -- 536
  { [=[probe.part(root.createBiome("forest", 5, 0, 1), 8)]=], [=[]=], function() return probe.part(root.createBiome("forest", 5, 0, 1), 8) end }, -- 537
  { [=[root.createBiome("nothing", 5, 0, 1)]=], [=[]=], function() return root.createBiome("nothing", 5, 0, 1) end }, -- 538
  { [=[root.techType("dash")]=], [=[]=], function() return root.techType("dash") end }, -- 539
  { [=[root.techType("doublejump")]=], [=[]=], function() return root.techType("doublejump") end }, -- 540
  { [=[root.techType("nothing")]=], [=[]=], function() return root.techType("nothing") end }, -- 541
  { [=[root.hasTech("dash")]=], [=[]=], function() return root.hasTech("dash") end }, -- 542
  { [=[root.hasTech("nothing")]=], [=[]=], function() return root.hasTech("nothing") end }, -- 543
  { [=[root.techConfig("dash")]=], [=[]=], function() return root.techConfig("dash") end }, -- 544
  { [=[root.techConfig("nothing")]=], [=[]=], function() return root.techConfig("nothing") end }, -- 545
  { [=[root.treeStemDirectory("nothing")]=], [=[]=], function() return root.treeStemDirectory("nothing") end }, -- 546
  { [=[root.treeStemDirectory("pineytree")]=], [=[]=], function() return root.treeStemDirectory("pineytree") end }, -- 547
  { [=[root.treeStemDirectory("branchtree")]=], [=[]=], function() return root.treeStemDirectory("branchtree") end }, -- 548
  { [=[root.treeFoliageDirectory("nothing")]=], [=[]=], function() return root.treeFoliageDirectory("nothing") end }, -- 549
  { [=[root.treeFoliageDirectory("branchleaves")]=], [=[]=], function() return root.treeFoliageDirectory("branchleaves") end }, -- 550
  { [=[root.collection("fossils")]=], [=[]=], function() return root.collection("fossils") end }, -- 551
  { [=[root.collection("nothing")]=], [=[]=], function() return root.collection("nothing") end }, -- 552
  { [=[root.collectables("bugs")]=], [=[]=], function() return root.collectables("bugs") end }, -- 553
  { [=[root.collectables("fossils")]=], [=[]=], function() return root.collectables("fossils") end }, -- 554
  { [=[root.collectables("nothing")]=], [=[]=], function() return root.collectables("nothing") end }, -- 555
  { [=[root.elementalResistance("fire")]=], [=[]=], function() return root.elementalResistance("fire") end }, -- 556
  { [=[root.elementalResistance("firebroadsword")]=], [=[]=], function() return root.elementalResistance("firebroadsword") end }, -- 557
  { [=[root.elementalResistance("default")]=], [=[]=], function() return root.elementalResistance("default") end }, -- 558
  { [=[root.elementalResistance("nothing")]=], [=[]=], function() return root.elementalResistance("nothing") end }, -- 559
  { [=[root.dungeonMetadata("testarena")]=], [=[]=], function() return root.dungeonMetadata("testarena") end }, -- 560
  { [=[root.dungeonMetadata("nothing")]=], [=[]=], function() return root.dungeonMetadata("nothing") end }, -- 561
  { [=[root.systemObjectTypeConfig("spacestation")]=], [=[]=], function() return root.systemObjectTypeConfig("spacestation") end }, -- 562
  { [=[root.systemObjectTypeConfig("nothing")]=], [=[]=], function() return root.systemObjectTypeConfig("nothing") end }, -- 563
  { [=[root.makeCurrentVersionedJson("Item", { name = "ironbar", count = 1, parameters = {} })]=], [=[]=], function() return root.makeCurrentVersionedJson("Item", { name = "ironbar", count = 1, parameters = {} }) end }, -- 564
  { [=[root.makeCurrentVersionedJson("nothing", {})]=], [=[]=], function() return root.makeCurrentVersionedJson("nothing", {}) end }, -- 565
  { [=[root.loadVersionedJson(root.makeCurrentVersionedJson("Item", { name = "ironbar", count = 1, parameters = {} }), "Item")]=], [=[]=], function() return root.loadVersionedJson(root.makeCurrentVersionedJson("Item", { name = "ironbar", count = 1, parameters = {} }), "Item") end }, -- 566
  { [=[root.loadVersionedJson({ id = "Item", version = 1, content = {} }, "PlayerEntity")]=], [=[]=], function() return root.loadVersionedJson({ id = "Item", version = 1, content = {} }, "PlayerEntity") end }, -- 567
}
probeCases.world = {
  { [=[world.type()]=], [=[]=], function() return world.type() end }, -- 570
  { [=[world.size()]=], [=[]=], function() return world.size() end }, -- 571
  { [=[world.threatLevel()]=], [=[]=], function() return world.threatLevel() end }, -- 572
  { [=[world.terrestrial()]=], [=[]=], function() return world.terrestrial() end }, -- 573
  { [=[world.surfaceLevel()]=], [=[]=], function() return world.surfaceLevel() end }, -- 574
  { [=[world.dayLength()]=], [=[]=], function() return world.dayLength() end }, -- 575
  { [=[world.inSurfaceLayer(at(0, 0))]=], [=[]=], function() return world.inSurfaceLayer(at(0, 0)) end }, -- 576
  { [=[world.inSurfaceLayer({ 5, 1000 })]=], [=[]=], function() return world.inSurfaceLayer({ 5, 1000 }) end }, -- 577
  { [=[world.fidelity()]=], [=[]=], function() return world.fidelity() end }, -- 578
  { [=[world.flyingType()]=], [=[]=], function() return world.flyingType() end }, -- 579
  { [=[world.warpPhase()]=], [=[]=], function() return world.warpPhase() end }, -- 580
  { [=[world.time()]=], [=[~]=], function() return world.time() end }, -- 581
  { [=[world.day()]=], [=[~]=], function() return world.day() end }, -- 582
  { [=[world.timeOfDay()]=], [=[~]=], function() return world.timeOfDay() end }, -- 583
  { [=[world.skyTime()]=], [=[~]=], function() return world.skyTime() end }, -- 584
  { [=[world.magnitude({ 0, 0 }, { 3, 4 })]=], [=[]=], function() return world.magnitude({ 0, 0 }, { 3, 4 }) end }, -- 585
  { [=[world.magnitude({ 3, 4 })]=], [=[]=], function() return world.magnitude({ 3, 4 }) end }, -- 586
  { [=[world.magnitude({ 1, 0 }, { 1999, 0 })]=], [=[]=], function() return world.magnitude({ 1, 0 }, { 1999, 0 }) end }, -- 587
  { [=[world.distance({ 1, 0 }, { 1999, 5 })]=], [=[]=], function() return world.distance({ 1, 0 }, { 1999, 5 }) end }, -- 588
  { [=[world.distance({ 1999, 0 }, { 1, 5 })]=], [=[]=], function() return world.distance({ 1999, 0 }, { 1, 5 }) end }, -- 589
  { [=[world.distance({ 0, 0 }, { 1000, 0 })]=], [=[]=], function() return world.distance({ 0, 0 }, { 1000, 0 }) end }, -- 590
  { [=[world.distance({ 0, 0 }, { -1000.5, 0 })]=], [=[]=], function() return world.distance({ 0, 0 }, { -1000.5, 0 }) end }, -- 591
  { [=[world.distance({ 1 }, { 2 })]=], [=[]=], function() return world.distance({ 1 }, { 2 }) end }, -- 592
  { [=[world.distance({ 1, 2, 3 }, { 2, 3 })]=], [=[]=], function() return world.distance({ 1, 2, 3 }, { 2, 3 }) end }, -- 593
  { [=[world.distance({ x = 1, y = 2 }, { 2, 3 })]=], [=[]=], function() return world.distance({ x = 1, y = 2 }, { 2, 3 }) end }, -- 594
  { [=[world.xwrap(2001)]=], [=[]=], function() return world.xwrap(2001) end }, -- 595
  { [=[world.xwrap(-1)]=], [=[]=], function() return world.xwrap(-1) end }, -- 596
  { [=[world.xwrap({ 2001.5, 5 })]=], [=[]=], function() return world.xwrap({ 2001.5, 5 }) end }, -- 597
  { [=[world.xwrap({ -1.5, 5 })]=], [=[]=], function() return world.xwrap({ -1.5, 5 }) end }, -- 598
  { [=[world.xwrap("a")]=], [=[]=], function() return world.xwrap("a") end }, -- 599
  { [=[world.nearestTo(1, 1999)]=], [=[]=], function() return world.nearestTo(1, 1999) end }, -- 600
  { [=[world.nearestTo({ 1, 0 }, { 1999, 0 })]=], [=[]=], function() return world.nearestTo({ 1, 0 }, { 1999, 0 }) end }, -- 601
  { [=[world.nearestTo({ 1, 0 }, 1999)]=], [=[]=], function() return world.nearestTo({ 1, 0 }, 1999) end }, -- 602
  { [=[world.nearestTo(1999, { 1, 5 })]=], [=[]=], function() return world.nearestTo(1999, { 1, 5 }) end }, -- 603
  { [=[world.nearestTo(5, 10)]=], [=[]=], function() return world.nearestTo(5, 10) end }, -- 604
  { [=[world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 5, 5 })]=], [=[]=], function() return world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 5, 5 }) end }, -- 605
  { [=[world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 15, 5 })]=], [=[]=], function() return world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 15, 5 }) end }, -- 606
  { [=[world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 2005, 5 })]=], [=[]=], function() return world.polyContains({ { 0, 0 }, { 10, 0 }, { 10, 10 }, { 0, 10 } }, { 2005, 5 }) end }, -- 607
  { [=[world.polyContains({}, { 5, 5 })]=], [=[]=], function() return world.polyContains({}, { 5, 5 }) end }, -- 608
  { [=[probe.grid(function(p) return world.material(p, "foreground") end)]=], [=[]=], function() return probe.grid(function(p) return world.material(p, "foreground") end) end }, -- 609
  { [=[probe.grid(function(p) return world.material(p, "background") end)]=], [=[]=], function() return probe.grid(function(p) return world.material(p, "background") end) end }, -- 610
  { [=[probe.grid(function(p) return world.mod(p, "foreground") end)]=], [=[]=], function() return probe.grid(function(p) return world.mod(p, "foreground") end) end }, -- 611
  { [=[probe.grid(function(p) return world.mod(p, "background") end)]=], [=[]=], function() return probe.grid(function(p) return world.mod(p, "background") end) end }, -- 612
  { [=[probe.grid(function(p) return world.materialColor(p, "foreground") end)]=], [=[]=], function() return probe.grid(function(p) return world.materialColor(p, "foreground") end) end }, -- 613
  { [=[probe.grid(function(p) return world.materialHueShift(p, "foreground") end)]=], [=[]=], function() return probe.grid(function(p) return world.materialHueShift(p, "foreground") end) end }, -- 614
  { [=[probe.grid(function(p) return world.modHueShift(p, "foreground") end)]=], [=[]=], function() return probe.grid(function(p) return world.modHueShift(p, "foreground") end) end }, -- 615
  { [=[probe.grid(function(p) return world.liquidAt(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.liquidAt(p) end) end }, -- 616
  { [=[probe.grid(function(p) return world.gravity(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.gravity(p) end) end }, -- 617
  { [=[probe.grid(function(p) return world.breathable(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.breathable(p) end) end }, -- 618
  { [=[probe.grid(function(p) return world.underground(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.underground(p) end) end }, -- 619
  { [=[probe.grid(function(p) return world.isTileProtected(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.isTileProtected(p) end) end }, -- 620
  { [=[probe.grid(function(p) return world.dungeonId(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.dungeonId(p) end) end }, -- 621
  { [=[probe.grid(function(p) return world.lightLevel(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.lightLevel(p) end) end }, -- 622
  { [=[probe.grid(function(p) return world.pointTileCollision(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.pointTileCollision(p) end) end }, -- 623
  { [=[probe.grid(function(p) return world.pointTileCollision(p, { "Platform" }) end)]=], [=[]=], function() return probe.grid(function(p) return world.pointTileCollision(p, { "Platform" }) end) end }, -- 624
  { [=[probe.grid(function(p) return world.pointCollision(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.pointCollision(p) end) end }, -- 625
  { [=[probe.grid(function(p) return world.tileIsOccupied(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.tileIsOccupied(p) end) end }, -- 626
  { [=[probe.grid(function(p) return world.tileIsOccupied(p, false) end)]=], [=[]=], function() return probe.grid(function(p) return world.tileIsOccupied(p, false) end) end }, -- 627
  { [=[probe.grid(function(p) return world.tileIsOccupied(p, true, true) end)]=], [=[]=], function() return probe.grid(function(p) return world.tileIsOccupied(p, true, true) end) end }, -- 628
  { [=[probe.grid(function(p) return world.rectTileCollision({ p[1] - 2, p[2] - 2, p[1] + 2, p[2] + 2 }) end)]=], [=[]=], function() return probe.grid(function(p) return world.rectTileCollision({ p[1] - 2, p[2] - 2, p[1] + 2, p[2] + 2 }) end) end }, -- 629
  { [=[probe.grid(function(p) return world.lineTileCollision(P, p) end)]=], [=[]=], function() return probe.grid(function(p) return world.lineTileCollision(P, p) end) end }, -- 630
  { [=[probe.grid(function(p) return world.lineTileCollisionPoint(P, p) end)]=], [=[]=], function() return probe.grid(function(p) return world.lineTileCollisionPoint(P, p) end) end }, -- 631
  { [=[(function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + -12 }) or 0 end return out end)()]=], [=[]=], function() return (function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + -12 }) or 0 end return out end)() end }, -- 632
  { [=[(function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + -6 }) or 0 end return out end)()]=], [=[]=], function() return (function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + -6 }) or 0 end return out end)() end }, -- 633
  { [=[(function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 0 }) or 0 end return out end)()]=], [=[]=], function() return (function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 0 }) or 0 end return out end)() end }, -- 634
  { [=[(function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 6 }) or 0 end return out end)()]=], [=[]=], function() return (function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 6 }) or 0 end return out end)() end }, -- 635
  { [=[(function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 12 }) or 0 end return out end)()]=], [=[]=], function() return (function() local out = {} for dx = -24, 24, 4 do out[#out + 1] = world.lineTileCollisionPoint(P, { P[1] + dx, P[2] + 12 }) or 0 end return out end)() end }, -- 636
  { [=[probe.grid(function(p) return world.lineCollision(P, p) end)]=], [=[]=], function() return probe.grid(function(p) return world.lineCollision(P, p) end) end }, -- 637
  { [=[probe.grid(function(p) return #world.collisionBlocksAlongLine(P, p) end)]=], [=[]=], function() return probe.grid(function(p) return #world.collisionBlocksAlongLine(P, p) end) end }, -- 638
  { [=[probe.grid(function(p) return #world.liquidAlongLine(P, p) end)]=], [=[]=], function() return probe.grid(function(p) return #world.liquidAlongLine(P, p) end) end }, -- 639
  { [=[probe.grid(function(p) return world.polyCollision({ { -1, -1 }, { 1, -1 }, { 0, 1 } }, p) end)]=], [=[]=], function() return probe.grid(function(p) return world.polyCollision({ { -1, -1 }, { 1, -1 }, { 0, 1 } }, p) end) end }, -- 640
  { [=[probe.grid(function(p) return world.resolvePolyCollision({ { -1, -1 }, { 1, -1 }, { 0, 1 } }, p, 5) end)]=], [=[]=], function() return probe.grid(function(p) return world.resolvePolyCollision({ { -1, -1 }, { 1, -1 }, { 0, 1 } }, p, 5) end) end }, -- 641
  { [=[probe.grid(function(p) return world.biomeBlocksAt(p) end)]=], [=[]=], function() return probe.grid(function(p) return world.biomeBlocksAt(p) end) end }, -- 642
  { [=[world.material(at(0, 0), "nothing")]=], [=[]=], function() return world.material(at(0, 0), "nothing") end }, -- 643
  { [=[world.material(at(0, 0))]=], [=[]=], function() return world.material(at(0, 0)) end }, -- 644
  { [=[world.material({ -5, -5 }, "foreground")]=], [=[]=], function() return world.material({ -5, -5 }, "foreground") end }, -- 645
  { [=[world.material({ 5, 5000 }, "foreground")]=], [=[]=], function() return world.material({ 5, 5000 }, "foreground") end }, -- 646
  { [=[world.material({ 1.7, 2.9 }, "foreground")]=], [=[]=], function() return world.material({ 1.7, 2.9 }, "foreground") end }, -- 647
  { [=[world.mod({ 5, 5000 }, "foreground")]=], [=[]=], function() return world.mod({ 5, 5000 }, "foreground") end }, -- 648
  { [=[world.liquidAt(rect(-20, -20, 20, 20))]=], [=[]=], function() return world.liquidAt(rect(-20, -20, 20, 20)) end }, -- 649
  { [=[world.liquidAt({ 5, 5000 })]=], [=[]=], function() return world.liquidAt({ 5, 5000 }) end }, -- 650
  { [=[world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), { "Block" }, 3)]=], [=[]=], function() return world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), { "Block" }, 3) end }, -- 651
  { [=[world.collisionBlocksAlongLine(at(-20, 10), at(20, -20))]=], [=[]=], function() return world.collisionBlocksAlongLine(at(-20, 10), at(20, -20)) end }, -- 652
  { [=[world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), nil, 0)]=], [=[]=], function() return world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), nil, 0) end }, -- 653
  { [=[world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), nil, -1)]=], [=[]=], function() return world.collisionBlocksAlongLine(at(-20, 10), at(20, -20), nil, -1) end }, -- 654
  { [=[world.lineCollision(at(0, 10), at(0, -30))]=], [=[]=], function() return world.lineCollision(at(0, 10), at(0, -30)) end }, -- 655
  { [=[world.lineCollision(at(0, 10), at(0, -30), { "Block", "Slippery" })]=], [=[]=], function() return world.lineCollision(at(0, 10), at(0, -30), { "Block", "Slippery" }) end }, -- 656
  { [=[world.lineCollision(at(0, 10), at(0, -30), { "Nothing" })]=], [=[]=], function() return world.lineCollision(at(0, 10), at(0, -30), { "Nothing" }) end }, -- 657
  { [=[world.rectCollision(rect(-5, -5, 5, 5))]=], [=[]=], function() return world.rectCollision(rect(-5, -5, 5, 5)) end }, -- 658
  { [=[world.rectCollision(rect(-5, -5, 5, 5), { "Null", "Block", "Dynamic" })]=], [=[]=], function() return world.rectCollision(rect(-5, -5, 5, 5), { "Null", "Block", "Dynamic" }) end }, -- 659
  { [=[world.rectCollision({ 5, 5, -5, -5 })]=], [=[]=], function() return world.rectCollision({ 5, 5, -5, -5 }) end }, -- 660
  { [=[world.pointTileCollision(at(0, 0), {})]=], [=[]=], function() return world.pointTileCollision(at(0, 0), {}) end }, -- 661
  { [=[world.pointTileCollision(at(0, 0), { "platform" })]=], [=[]=], function() return world.pointTileCollision(at(0, 0), { "platform" }) end }, -- 662
  { [=[world.breathable({ -100, 5 })]=], [=[]=], function() return world.breathable({ -100, 5 }) end }, -- 663
  { [=[world.gravity({ 5, 5000 })]=], [=[]=], function() return world.gravity({ 5, 5000 }) end }, -- 664
  { [=[world.getProperty("luaprobe.none")]=], [=[]=], function() return world.getProperty("luaprobe.none") end }, -- 665
  { [=[world.getProperty("luaprobe.none", 5)]=], [=[]=], function() return world.getProperty("luaprobe.none", 5) end }, -- 666
  { [=[world.getProperty("luaprobe.none", { 1 })]=], [=[]=], function() return world.getProperty("luaprobe.none", { 1 }) end }, -- 667
  { [=[world.setProperty("luaprobe.a", { x = { 1, 2.5, "s" } })]=], [=[!]=], function() world.setProperty("luaprobe.a", { x = { 1, 2.5, "s" } }) end }, -- 668
  { [=[world.getProperty("luaprobe.a")]=], [=[]=], function() return world.getProperty("luaprobe.a") end }, -- 669
  { [=[world.getProperty("luaprobe.a.x")]=], [=[]=], function() return world.getProperty("luaprobe.a.x") end }, -- 670
  { [=[world.setProperty("luaprobe.a", nil)]=], [=[!]=], function() world.setProperty("luaprobe.a", nil) end }, -- 671
  { [=[world.getProperty("luaprobe.a", "gone")]=], [=[]=], function() return world.getProperty("luaprobe.a", "gone") end }, -- 672
  { [=[world.setProperty("luaprobe.f", function() end)]=], [=[]=], function() return world.setProperty("luaprobe.f", function() end) end }, -- 673
  { [=[world.setProperty(5, 5)]=], [=[]=], function() return world.setProperty(5, 5) end }, -- 674
  { [=[world.getProperty(5)]=], [=[]=], function() return world.getProperty(5) end }, -- 675
  { [=[world.regionActive(rect(-5, -5, 5, 5))]=], [=[]=], function() return world.regionActive(rect(-5, -5, 5, 5)) end }, -- 676
  { [=[world.regionActive({ 5, 5, 6, 6 })]=], [=[]=], function() return world.regionActive({ 5, 5, 6, 6 }) end }, -- 677
  { [=[world.loadRegion(rect(-5, -5, 5, 5))]=], [=[]=], function() return world.loadRegion(rect(-5, -5, 5, 5)) end }, -- 678
  { [=[world.isPlayerModified({ 1, 1, 2, 2 })]=], [=[]=], function() return world.isPlayerModified({ 1, 1, 2, 2 }) end }, -- 679
  { [=[world.isVisibleToPlayer(rect(-5, -5, 5, 5))]=], [=[]=], function() return world.isVisibleToPlayer(rect(-5, -5, 5, 5)) end }, -- 680
  { [=[world.isVisibleToPlayer({ 5, 5, 6, 6 })]=], [=[]=], function() return world.isVisibleToPlayer({ 5, 5, 6, 6 }) end }, -- 681
  { [=[world.universeFlagSet("luaprobe_flag")]=], [=[]=], function() return world.universeFlagSet("luaprobe_flag") end }, -- 682
  { [=[world.setUniverseFlag("luaprobe_flag")]=], [=[!]=], function() world.setUniverseFlag("luaprobe_flag") end }, -- 683
  { [=[world.universeFlagSet("luaprobe_flag")  #2]=], [=[]=], function() return world.universeFlagSet("luaprobe_flag") end }, -- 684
  { [=[world.universeFlags()]=], [=[]=], function() return world.universeFlags() end }, -- 685
  { [=[#world.players()]=], [=[]=], function() return #world.players() end }, -- 686
  { [=[world.loadUniqueEntity("luaprobe-nothing")]=], [=[]=], function() return world.loadUniqueEntity("luaprobe-nothing") end }, -- 687
  { [=[world.debugPoint({ 1, 2 }, "red")]=], [=[]=], function() return world.debugPoint({ 1, 2 }, "red") end }, -- 688
  { [=[world.debugPoint({ 1, 2 }, { 255, 0, 0 })]=], [=[]=], function() return world.debugPoint({ 1, 2 }, { 255, 0, 0 }) end }, -- 689
  { [=[world.debugPoint({ 1, 2 }, "notacolor")]=], [=[]=], function() return world.debugPoint({ 1, 2 }, "notacolor") end }, -- 690
  { [=[world.debugLine({ 1, 2 }, { 3, 4 }, "red")]=], [=[]=], function() return world.debugLine({ 1, 2 }, { 3, 4 }, "red") end }, -- 691
  { [=[world.debugPoly({ { 1, 2 }, { 3, 4 }, { 5, 6 } }, "red")]=], [=[]=], function() return world.debugPoly({ { 1, 2 }, { 3, 4 }, { 5, 6 } }, "red") end }, -- 692
  { [=[world.debugText("a %s", 1, { 1, 2 }, "red")]=], [=[]=], function() return world.debugText("a %s", 1, { 1, 2 }, "red") end }, -- 693
  { [=[world.debugText("a")]=], [=[]=], function() return world.debugText("a") end }, -- 694
  { [=[world.windLevel(at(0, 0))]=], [=[~]=], function() return world.windLevel(at(0, 0)) end }, -- 695
  { [=[(function() local p = world.findPlatformerPath(at(0, 0), at(8, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40, returnBest = true }) return p and #p end)()]=], [=[]=], function() return (function() local p = world.findPlatformerPath(at(0, 0), at(8, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40, returnBest = true }) return p and #p end)() end }, -- 696
  { [=[world.findPlatformerPath(at(0, 0), at(8, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40 })]=], [=[]=], function() return world.findPlatformerPath(at(0, 0), at(8, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40 }) end }, -- 697
  { [=[(function() local f = world.platformerPathStart(at(0, 0), at(6, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40, returnBest = true }) return f:explore(0), f:explore(5000), f:result() end)()]=], [=[]=], function() return (function() local f = world.platformerPathStart(at(0, 0), at(6, 0), root.monsterMovementSettings("poptop", 5), { maxDistance = 40, returnBest = true }) return f:explore(0), f:explore(5000), f:result() end)() end }, -- 698
}
probeCases.build = {
  { [=[world.setTileProtection(world.dungeonId(at(0, 0)), false)]=], [=[!]=], function() world.setTileProtection(world.dungeonId(at(0, 0)), false) end }, -- 701
  { [=[world.setTileProtection(65535, false)]=], [=[!]=], function() world.setTileProtection(65535, false) end }, -- 702
  { [=[world.isTileProtected(at(0, 0))]=], [=[]=], function() return world.isTileProtected(at(0, 0)) end }, -- 703
  { [=[ids = {}]=], [=[!]=], function() ids = {} end }, -- 704
  { [=[base = at(0, 0); while world.pointTileCollision(base) do base[2] = base[2] + 1 end; for i = 1, 200 do if world.pointTileCollision({ base[1], base[2] - 1 }) then break end base[2] = base[2] - 1 end; base = { math.floor(base[1]), math.floor(base[2]) }]=], [=[!]=], function() base = at(0, 0); while world.pointTileCollision(base) do base[2] = base[2] + 1 end; for i = 1, 200 do if world.pointTileCollision({ base[1], base[2] - 1 }) then break end base[2] = base[2] - 1 end; base = { math.floor(base[1]), math.floor(base[2]) } end }, -- 705
  { [=[base[1] - math.floor(P[1]), base[2] - math.floor(P[2])]=], [=[]=], function() return base[1] - math.floor(P[1]), base[2] - math.floor(P[2]) end }, -- 706
  { [=[world.placeMaterial({ base[1], base[2] }, "foreground", "dirt")]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "foreground", "dirt") end }, -- 707
  { [=[world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", nil, true)]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", nil, true) end }, -- 708
  { [=[world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", 5, true)]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", 5, true) end }, -- 709
  { [=[world.material(base, "foreground")]=], [=[]=], function() return world.material(base, "foreground") end }, -- 710
  { [=[world.placeMaterial({ base[1], base[2] }, "foreground", "nothing", 5, true)]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "foreground", "nothing", 5, true) end }, -- 711
  { [=[world.placeMaterial({ base[1], base[2] }, "nothing", "dirt", 5, true)]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "nothing", "dirt", 5, true) end }, -- 712
  { [=[world.placeMaterial({ base[1], base[2] + 40 }, "foreground", "dirt", 5, true)]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] + 40 }, "foreground", "dirt", 5, true) end }, -- 713
  { [=[world.placeMod({ base[1], base[2] }, "foreground", "grass", 0, true)]=], [=[]=], function() return world.placeMod({ base[1], base[2] }, "foreground", "grass", 0, true) end }, -- 714
  { [=[world.mod(base, "foreground")]=], [=[]=], function() return world.mod(base, "foreground") end }, -- 715
  { [=[world.modHueShift(base, "foreground")]=], [=[]=], function() return world.modHueShift(base, "foreground") end }, -- 716
  { [=[world.placeMod({ base[1], base[2] }, "foreground", "nothing", 0, true)]=], [=[]=], function() return world.placeMod({ base[1], base[2] }, "foreground", "nothing", 0, true) end }, -- 717
  { [=[world.materialHueShift(base, "foreground")]=], [=[]=], function() return world.materialHueShift(base, "foreground") end }, -- 718
  { [=[world.materialColor(base, "foreground")]=], [=[]=], function() return world.materialColor(base, "foreground") end }, -- 719
  { [=[world.setMaterialColor(base, "foreground", 3)]=], [=[]=], function() return world.setMaterialColor(base, "foreground", 3) end }, -- 720
  { [=[world.materialColor(base, "foreground")  #2]=], [=[]=], function() return world.materialColor(base, "foreground") end }, -- 721
  { [=[world.setMaterialColor(base, "foreground", 99)]=], [=[]=], function() return world.setMaterialColor(base, "foreground", 99) end }, -- 722
  { [=[world.materialColor(base, "foreground")  #3]=], [=[]=], function() return world.materialColor(base, "foreground") end }, -- 723
  { [=[world.damageTiles({ base }, "foreground", base, "blockish", 0.1, 0)]=], [=[]=], function() return world.damageTiles({ base }, "foreground", base, "blockish", 0.1, 0) end }, -- 724
  { [=[world.damageTiles({ base }, "foreground", base, "nothing", 0.1, 0)]=], [=[]=], function() return world.damageTiles({ base }, "foreground", base, "nothing", 0.1, 0) end }, -- 725
  { [=[world.damageTiles({ base }, "foreground", base, "blockish", 1000, 0)]=], [=[]=], function() return world.damageTiles({ base }, "foreground", base, "blockish", 1000, 0) end }, -- 726
  { [=[world.material(base, "foreground")  #2]=], [=[]=], function() return world.material(base, "foreground") end }, -- 727
  { [=[world.damageTiles({ base }, "foreground", base, "blockish", 1000)]=], [=[]=], function() return world.damageTiles({ base }, "foreground", base, "blockish", 1000) end }, -- 728
  { [=[world.damageTiles({}, "foreground", base, "blockish", 1000)]=], [=[]=], function() return world.damageTiles({}, "foreground", base, "blockish", 1000) end }, -- 729
  { [=[world.damageTileArea(base, 1.5, "background", base, "blockish", 0.01, 0)]=], [=[]=], function() return world.damageTileArea(base, 1.5, "background", base, "blockish", 0.01, 0) end }, -- 730
  { [=[for i = -14, 14 do for j = 0, 8 do local p = { base[1] + i, base[2] + j } world.damageTiles({ p }, "foreground", p, "blockish", 9999, 0) world.placeMaterial(p, "background", "cobblestone", 0, true) end end]=], [=[!]=], function() for i = -14, 14 do for j = 0, 8 do local p = { base[1] + i, base[2] + j } world.damageTiles({ p }, "foreground", p, "blockish", 9999, 0) world.placeMaterial(p, "background", "cobblestone", 0, true) end end end }, -- 731
  { [=[for i = -14, 14 do world.placeMaterial({ base[1] + i, base[2] - 1 }, "foreground", "cobblestone", 0, true) end]=], [=[!]=], function() for i = -14, 14 do world.placeMaterial({ base[1] + i, base[2] - 1 }, "foreground", "cobblestone", 0, true) end end }, -- 732
  { [=[(function() local o = "" for j = -1, 8 do for i = -14, 14 do o = o .. (world.material({ base[1] + i, base[2] + j }, "foreground") and "#" or ".") end o = o .. "/" end return o end)()]=], [=[]=], function() return (function() local o = "" for j = -1, 8 do for i = -14, 14 do o = o .. (world.material({ base[1] + i, base[2] + j }, "foreground") and "#" or ".") end o = o .. "/" end return o end)() end }, -- 733
  { [=[(function() local o = "" for j = -1, 8 do for i = -14, 14 do o = o .. (world.material({ base[1] + i, base[2] + j }, "background") and "#" or ".") end o = o .. "/" end return o end)()]=], [=[]=], function() return (function() local o = "" for j = -1, 8 do for i = -14, 14 do o = o .. (world.material({ base[1] + i, base[2] + j }, "background") and "#" or ".") end o = o .. "/" end return o end)() end }, -- 734
  { [=[world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 1, 0.5)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 1, 0.5) end }, -- 735
  { [=[world.liquidAt({ base[1] + 10, base[2] + 3 })]=], [=[]=], function() return world.liquidAt({ base[1] + 10, base[2] + 3 }) end }, -- 736
  { [=[world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 1, 0.25)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 1, 0.25) end }, -- 737
  { [=[world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 2, 0.5)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 2, 0.5) end }, -- 738
  { [=[world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 251, 0.5)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] + 3 }, 251, 0.5) end }, -- 739
  { [=[world.spawnLiquid({ base[1] + 10, base[2] + 3 }, "water", 0.5)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] + 3 }, "water", 0.5) end }, -- 740
  { [=[world.destroyLiquid({ base[1] + 10, base[2] + 3 })]=], [=[]=], function() return world.destroyLiquid({ base[1] + 10, base[2] + 3 }) end }, -- 741
  { [=[world.destroyLiquid({ base[1] + 10, base[2] + 3 })  #2]=], [=[]=], function() return world.destroyLiquid({ base[1] + 10, base[2] + 3 }) end }, -- 742
  { [=[world.material({ base[1] + 10, base[2] - 1 }, "foreground")]=], [=[]=], function() return world.material({ base[1] + 10, base[2] - 1 }, "foreground") end }, -- 743
  { [=[world.pointTileCollision({ base[1] + 10, base[2] - 1 })]=], [=[]=], function() return world.pointTileCollision({ base[1] + 10, base[2] - 1 }) end }, -- 744
  { [=[world.spawnLiquid({ base[1] + 10, base[2] - 1 }, 1, 0.5)]=], [=[]=], function() return world.spawnLiquid({ base[1] + 10, base[2] - 1 }, 1, 0.5) end }, -- 745
  { [=[world.forceDestroyLiquid({ base[1] + 10, base[2] + 3 })]=], [=[]=], function() return world.forceDestroyLiquid({ base[1] + 10, base[2] + 3 }) end }, -- 746
  { [=[world.setDungeonGravity(world.dungeonId(base), 10)]=], [=[]=], function() return world.setDungeonGravity(world.dungeonId(base), 10) end }, -- 747
  { [=[world.gravity(base)]=], [=[]=], function() return world.gravity(base) end }, -- 748
  { [=[world.setDungeonGravity(world.dungeonId(base))]=], [=[]=], function() return world.setDungeonGravity(world.dungeonId(base)) end }, -- 749
  { [=[world.gravity(base)  #2]=], [=[]=], function() return world.gravity(base) end }, -- 750
  { [=[world.setDungeonBreathable(world.dungeonId(base), false)]=], [=[]=], function() return world.setDungeonBreathable(world.dungeonId(base), false) end }, -- 751
  { [=[world.breathable(base)]=], [=[]=], function() return world.breathable(base) end }, -- 752
  { [=[world.setDungeonBreathable(world.dungeonId(base))]=], [=[]=], function() return world.setDungeonBreathable(world.dungeonId(base)) end }, -- 753
  { [=[world.breathable(base)  #2]=], [=[]=], function() return world.breathable(base) end }, -- 754
  { [=[world.setDungeonId({ base[1], base[2], base[1] + 2, base[2] + 2 }, 77)]=], [=[]=], function() return world.setDungeonId({ base[1], base[2], base[1] + 2, base[2] + 2 }, 77) end }, -- 755
  { [=[world.dungeonId(base)]=], [=[]=], function() return world.dungeonId(base) end }, -- 756
  { [=[world.dungeonId({ base[1] + 2, base[2] + 2 })]=], [=[]=], function() return world.dungeonId({ base[1] + 2, base[2] + 2 }) end }, -- 757
  { [=[world.isTileProtected(base)]=], [=[]=], function() return world.isTileProtected(base) end }, -- 758
  { [=[world.setTileProtection(77, true)]=], [=[]=], function() return world.setTileProtection(77, true) end }, -- 759
  { [=[world.isTileProtected(base)  #2]=], [=[]=], function() return world.isTileProtected(base) end }, -- 760
  { [=[world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", 5, true)  #2]=], [=[]=], function() return world.placeMaterial({ base[1], base[2] }, "foreground", "dirt", 5, true) end }, -- 761
  { [=[world.placeObject("torch", { base[1], base[2] + 1 }, 1)]=], [=[]=], function() return world.placeObject("torch", { base[1], base[2] + 1 }, 1) end }, -- 762
  { [=[world.setTileProtection(77, false)]=], [=[]=], function() return world.setTileProtection(77, false) end }, -- 763
  { [=[world.placeDungeon("nothing", base)]=], [=[]=], function() return world.placeDungeon("nothing", base) end }, -- 764
  { [=[world.tryPlaceDungeon("nothing", base)]=], [=[]=], function() return world.tryPlaceDungeon("nothing", base) end }, -- 765
}
probeCases.entities = {
  { [=[world.placeObject("nothing", base)]=], [=[]=], function() return world.placeObject("nothing", base) end }, -- 768
  { [=[world.placeObject("woodencrate1", { base[1] + 6, base[2] })]=], [=[]=], function() return world.placeObject("woodencrate1", { base[1] + 6, base[2] }) end }, -- 769
  { [=[world.placeObject("woodencrate1", { base[1] + 6, base[2] })  #2]=], [=[]=], function() return world.placeObject("woodencrate1", { base[1] + 6, base[2] }) end }, -- 770
  { [=[world.placeObject("woodencrate1", { base[1] + 6, base[2] + 30 })]=], [=[]=], function() return world.placeObject("woodencrate1", { base[1] + 6, base[2] + 30 }) end }, -- 771
  { [=[world.placeObject("woodencrate1", { base[1] + 9, base[2] }, 1, { shortdescription = "Probe crate", level = 3 })]=], [=[]=], function() return world.placeObject("woodencrate1", { base[1] + 9, base[2] }, 1, { shortdescription = "Probe crate", level = 3 }) end }, -- 772
  { [=[world.tileIsOccupied({ base[1] + 6, base[2] })]=], [=[]=], function() return world.tileIsOccupied({ base[1] + 6, base[2] }) end }, -- 773
  { [=[world.objectAt({ base[1] + 6, base[2] }) == world.objectAt({ base[1] + 7, base[2] })]=], [=[]=], function() return world.objectAt({ base[1] + 6, base[2] }) == world.objectAt({ base[1] + 7, base[2] }) end }, -- 774
  { [=[type(world.objectAt({ base[1] + 6, base[2] }))]=], [=[]=], function() return type(world.objectAt({ base[1] + 6, base[2] })) end }, -- 775
  { [=[world.objectAt({ base[1], base[2] + 5 })]=], [=[]=], function() return world.objectAt({ base[1], base[2] + 5 }) end }, -- 776
  { [=[ids.crate = world.objectAt({ base[1] + 6, base[2] }); ids.crate2 = world.objectAt({ base[1] + 9, base[2] })]=], [=[!]=], function() ids.crate = world.objectAt({ base[1] + 6, base[2] }); ids.crate2 = world.objectAt({ base[1] + 9, base[2] }) end }, -- 777
  { [=[world.entityExists(ids.crate)]=], [=[]=], function() return world.entityExists(ids.crate) end }, -- 778
  { [=[world.entityType(ids.crate)]=], [=[]=], function() return world.entityType(ids.crate) end }, -- 779
  { [=[world.entityName(ids.crate)]=], [=[]=], function() return world.entityName(ids.crate) end }, -- 780
  { [=[world.entityTypeName(ids.crate)]=], [=[]=], function() return world.entityTypeName(ids.crate) end }, -- 781
  { [=[world.entityDescription(ids.crate)]=], [=[]=], function() return world.entityDescription(ids.crate) end }, -- 782
  { [=[world.entityDescription(ids.crate, "human")]=], [=[]=], function() return world.entityDescription(ids.crate, "human") end }, -- 783
  { [=[world.entityDescription(ids.crate2)]=], [=[]=], function() return world.entityDescription(ids.crate2) end }, -- 784
  { [=[(function() local p = world.entityPosition(ids.crate) return p[1] - base[1], p[2] - base[2] end)()]=], [=[]=], function() return (function() local p = world.entityPosition(ids.crate) return p[1] - base[1], p[2] - base[2] end)() end }, -- 785
  { [=[world.entityVelocity(ids.crate)]=], [=[]=], function() return world.entityVelocity(ids.crate) end }, -- 786
  { [=[world.entityMetaBoundBox(ids.crate)]=], [=[]=], function() return world.entityMetaBoundBox(ids.crate) end }, -- 787
  { [=[world.entityHealth(ids.crate)]=], [=[]=], function() return world.entityHealth(ids.crate) end }, -- 788
  { [=[world.entitySpecies(ids.crate)]=], [=[]=], function() return world.entitySpecies(ids.crate) end }, -- 789
  { [=[world.entityGender(ids.crate)]=], [=[]=], function() return world.entityGender(ids.crate) end }, -- 790
  { [=[world.entityPortrait(ids.crate, "full")]=], [=[]=], function() return world.entityPortrait(ids.crate, "full") end }, -- 791
  { [=[world.entityHandItem(ids.crate, "primary")]=], [=[]=], function() return world.entityHandItem(ids.crate, "primary") end }, -- 792
  { [=[world.entityHandItemDescriptor(ids.crate, "primary")]=], [=[]=], function() return world.entityHandItemDescriptor(ids.crate, "primary") end }, -- 793
  { [=[world.entityUniqueId(ids.crate)]=], [=[]=], function() return world.entityUniqueId(ids.crate) end }, -- 794
  { [=[world.entityDamageTeam(ids.crate)]=], [=[]=], function() return world.entityDamageTeam(ids.crate) end }, -- 795
  { [=[world.entityAggressive(ids.crate)]=], [=[]=], function() return world.entityAggressive(ids.crate) end }, -- 796
  { [=[world.entityCanDamage(ids.crate, ids.crate)]=], [=[]=], function() return world.entityCanDamage(ids.crate, ids.crate) end }, -- 797
  { [=[world.entityCurrency(ids.crate, "money")]=], [=[]=], function() return world.entityCurrency(ids.crate, "money") end }, -- 798
  { [=[world.entityHasCountOfItem(ids.crate, "money")]=], [=[]=], function() return world.entityHasCountOfItem(ids.crate, "money") end }, -- 799
  { [=[world.objectSpaces(ids.crate)]=], [=[]=], function() return world.objectSpaces(ids.crate) end }, -- 800
  { [=[world.farmableStage(ids.crate)]=], [=[]=], function() return world.farmableStage(ids.crate) end }, -- 801
  { [=[world.loungeableOccupied(ids.crate)]=], [=[]=], function() return world.loungeableOccupied(ids.crate) end }, -- 802
  { [=[world.isMonster(ids.crate)]=], [=[]=], function() return world.isMonster(ids.crate) end }, -- 803
  { [=[world.isNpc(ids.crate)]=], [=[]=], function() return world.isNpc(ids.crate) end }, -- 804
  { [=[world.monsterType(ids.crate)]=], [=[]=], function() return world.monsterType(ids.crate) end }, -- 805
  { [=[world.npcType(ids.crate)]=], [=[]=], function() return world.npcType(ids.crate) end }, -- 806
  { [=[world.stagehandType(ids.crate)]=], [=[]=], function() return world.stagehandType(ids.crate) end }, -- 807
  { [=[world.getObjectParameter(ids.crate, "shortdescription")]=], [=[]=], function() return world.getObjectParameter(ids.crate, "shortdescription") end }, -- 808
  { [=[world.getObjectParameter(ids.crate2, "shortdescription")]=], [=[]=], function() return world.getObjectParameter(ids.crate2, "shortdescription") end }, -- 809
  { [=[world.getObjectParameter(ids.crate2, "level")]=], [=[]=], function() return world.getObjectParameter(ids.crate2, "level") end }, -- 810
  { [=[world.getObjectParameter(ids.crate, "nothing")]=], [=[]=], function() return world.getObjectParameter(ids.crate, "nothing") end }, -- 811
  { [=[world.getObjectParameter(ids.crate, "nothing", 5)]=], [=[]=], function() return world.getObjectParameter(ids.crate, "nothing", 5) end }, -- 812
  { [=[world.getObjectParameter(ids.crate, "slotCount")]=], [=[]=], function() return world.getObjectParameter(ids.crate, "slotCount") end }, -- 813
  { [=[world.getNpcScriptParameter(ids.crate, "a", 5)]=], [=[]=], function() return world.getNpcScriptParameter(ids.crate, "a", 5) end }, -- 814
  { [=[world.entityPosition(987654)]=], [=[]=], function() return world.entityPosition(987654) end }, -- 815
  { [=[world.entityName(987654)]=], [=[]=], function() return world.entityName(987654) end }, -- 816
  { [=[world.entityType(987654)]=], [=[]=], function() return world.entityType(987654) end }, -- 817
  { [=[world.entityHealth(987654)]=], [=[]=], function() return world.entityHealth(987654) end }, -- 818
  { [=[world.entityAggressive(987654)]=], [=[]=], function() return world.entityAggressive(987654) end }, -- 819
  { [=[world.entityDamageTeam(987654)]=], [=[]=], function() return world.entityDamageTeam(987654) end }, -- 820
  { [=[world.objectSpaces(987654)]=], [=[]=], function() return world.objectSpaces(987654) end }, -- 821
  { [=[world.containerItems(987654)]=], [=[]=], function() return world.containerItems(987654) end }, -- 822
  { [=[world.getObjectParameter(987654, "a", 5)]=], [=[]=], function() return world.getObjectParameter(987654, "a", 5) end }, -- 823
  { [=[world.callScriptedEntity(987654, "x")]=], [=[]=], function() return world.callScriptedEntity(987654, "x") end }, -- 824
  { [=[world.callScriptedEntity(ids.crate, "x")]=], [=[]=], function() return world.callScriptedEntity(ids.crate, "x") end }, -- 825
  { [=[world.containerSize(ids.crate)]=], [=[]=], function() return world.containerSize(ids.crate) end }, -- 826
  { [=[world.containerItems(ids.crate)]=], [=[]=], function() return world.containerItems(ids.crate) end }, -- 827
  { [=[world.containerItemAt(ids.crate, 0)]=], [=[]=], function() return world.containerItemAt(ids.crate, 0) end }, -- 828
  { [=[world.containerItemAt(ids.crate, 999)]=], [=[]=], function() return world.containerItemAt(ids.crate, 999) end }, -- 829
  { [=[world.containerItemAt(ids.crate, -1)]=], [=[]=], function() return world.containerItemAt(ids.crate, -1) end }, -- 830
  { [=[world.containerAddItems(ids.crate, { name = "ironbar", count = 5 })]=], [=[]=], function() return world.containerAddItems(ids.crate, { name = "ironbar", count = 5 }) end }, -- 831
  { [=[world.containerAddItems(ids.crate, "nothing")]=], [=[]=], function() return world.containerAddItems(ids.crate, "nothing") end }, -- 832
  { [=[world.containerItems(ids.crate)  #2]=], [=[]=], function() return world.containerItems(ids.crate) end }, -- 833
  { [=[world.containerItemAt(ids.crate, 0)  #2]=], [=[]=], function() return world.containerItemAt(ids.crate, 0) end }, -- 834
  { [=[world.containerAvailable(ids.crate, "ironbar")]=], [=[]=], function() return world.containerAvailable(ids.crate, "ironbar") end }, -- 835
  { [=[world.containerAvailable(ids.crate, { name = "ironbar", count = 2 })]=], [=[]=], function() return world.containerAvailable(ids.crate, { name = "ironbar", count = 2 }) end }, -- 836
  { [=[world.containerAvailable(ids.crate, "copperbar")]=], [=[]=], function() return world.containerAvailable(ids.crate, "copperbar") end }, -- 837
  { [=[world.containerItemsCanFit(ids.crate, { name = "ironbar", count = 1 })]=], [=[]=], function() return world.containerItemsCanFit(ids.crate, { name = "ironbar", count = 1 }) end }, -- 838
  { [=[world.containerItemsCanFit(ids.crate, { name = "ironbar", count = 1000000 })]=], [=[]=], function() return world.containerItemsCanFit(ids.crate, { name = "ironbar", count = 1000000 }) end }, -- 839
  { [=[world.containerItemsFitWhere(ids.crate, { name = "ironbar", count = 1 })]=], [=[]=], function() return world.containerItemsFitWhere(ids.crate, { name = "ironbar", count = 1 }) end }, -- 840
  { [=[world.containerItemsFitWhere(ids.crate, { name = "copperbar", count = 1 })]=], [=[]=], function() return world.containerItemsFitWhere(ids.crate, { name = "copperbar", count = 1 }) end }, -- 841
  { [=[world.containerStackItems(ids.crate, { name = "ironbar", count = 1 })]=], [=[]=], function() return world.containerStackItems(ids.crate, { name = "ironbar", count = 1 }) end }, -- 842
  { [=[world.containerStackItems(ids.crate, { name = "copperbar", count = 1 })]=], [=[]=], function() return world.containerStackItems(ids.crate, { name = "copperbar", count = 1 }) end }, -- 843
  { [=[world.containerPutItemsAt(ids.crate, { name = "copperbar", count = 3 }, 2)]=], [=[]=], function() return world.containerPutItemsAt(ids.crate, { name = "copperbar", count = 3 }, 2) end }, -- 844
  { [=[world.containerPutItemsAt(ids.crate, { name = "goldbar", count = 3 }, 2)]=], [=[]=], function() return world.containerPutItemsAt(ids.crate, { name = "goldbar", count = 3 }, 2) end }, -- 845
  { [=[world.containerPutItemsAt(ids.crate, { name = "goldbar", count = 3 }, 999)]=], [=[]=], function() return world.containerPutItemsAt(ids.crate, { name = "goldbar", count = 3 }, 999) end }, -- 846
  { [=[world.containerSwapItems(ids.crate, { name = "goldbar", count = 1 }, 2)]=], [=[]=], function() return world.containerSwapItems(ids.crate, { name = "goldbar", count = 1 }, 2) end }, -- 847
  { [=[world.containerSwapItems(ids.crate, { name = "goldbar", count = 1 }, 2)  #2]=], [=[]=], function() return world.containerSwapItems(ids.crate, { name = "goldbar", count = 1 }, 2) end }, -- 848
  { [=[world.containerSwapItemsNoCombine(ids.crate, { name = "goldbar", count = 1 }, 2)]=], [=[]=], function() return world.containerSwapItemsNoCombine(ids.crate, { name = "goldbar", count = 1 }, 2) end }, -- 849
  { [=[world.containerItemApply(ids.crate, { name = "goldbar", count = 1 }, 2)]=], [=[]=], function() return world.containerItemApply(ids.crate, { name = "goldbar", count = 1 }, 2) end }, -- 850
  { [=[world.containerItems(ids.crate)  #3]=], [=[]=], function() return world.containerItems(ids.crate) end }, -- 851
  { [=[world.containerTakeNumItemsAt(ids.crate, 0, 2)]=], [=[]=], function() return world.containerTakeNumItemsAt(ids.crate, 0, 2) end }, -- 852
  { [=[world.containerTakeNumItemsAt(ids.crate, 0, 0)]=], [=[]=], function() return world.containerTakeNumItemsAt(ids.crate, 0, 0) end }, -- 853
  { [=[world.containerTakeNumItemsAt(ids.crate, 0, 100)]=], [=[]=], function() return world.containerTakeNumItemsAt(ids.crate, 0, 100) end }, -- 854
  { [=[world.containerTakeAt(ids.crate, 2)]=], [=[]=], function() return world.containerTakeAt(ids.crate, 2) end }, -- 855
  { [=[world.containerTakeAt(ids.crate, 2)  #2]=], [=[]=], function() return world.containerTakeAt(ids.crate, 2) end }, -- 856
  { [=[world.containerConsume(ids.crate, { name = "ironbar", count = 1 })]=], [=[]=], function() return world.containerConsume(ids.crate, { name = "ironbar", count = 1 }) end }, -- 857
  { [=[world.containerAddItems(ids.crate, { name = "ironbar", count = 5 })  #2]=], [=[]=], function() return world.containerAddItems(ids.crate, { name = "ironbar", count = 5 }) end }, -- 858
  { [=[world.containerConsume(ids.crate, { name = "ironbar", count = 2 })]=], [=[]=], function() return world.containerConsume(ids.crate, { name = "ironbar", count = 2 }) end }, -- 859
  { [=[world.containerConsume(ids.crate, { name = "ironbar", count = 99 })]=], [=[]=], function() return world.containerConsume(ids.crate, { name = "ironbar", count = 99 }) end }, -- 860
  { [=[world.containerConsumeAt(ids.crate, 0, 1)]=], [=[]=], function() return world.containerConsumeAt(ids.crate, 0, 1) end }, -- 861
  { [=[world.containerConsumeAt(ids.crate, 0, 99)]=], [=[]=], function() return world.containerConsumeAt(ids.crate, 0, 99) end }, -- 862
  { [=[world.containerConsumeAt(ids.crate, 5, 1)]=], [=[]=], function() return world.containerConsumeAt(ids.crate, 5, 1) end }, -- 863
  { [=[world.containerTakeAll(ids.crate)]=], [=[]=], function() return world.containerTakeAll(ids.crate) end }, -- 864
  { [=[world.containerTakeAll(ids.crate)  #2]=], [=[]=], function() return world.containerTakeAll(ids.crate) end }, -- 865
  { [=[world.containerOpen(ids.crate)]=], [=[]=], function() return world.containerOpen(ids.crate) end }, -- 866
  { [=[world.containerClose(ids.crate)]=], [=[]=], function() return world.containerClose(ids.crate) end }, -- 867
  { [=[#world.objectQuery(at(0, 0), 60, { name = "woodencrate1" })]=], [=[]=], function() return #world.objectQuery(at(0, 0), 60, { name = "woodencrate1" }) end }, -- 868
  { [=[#world.objectQuery(at(-20, -20), at(20, 20), { name = "woodencrate1" })]=], [=[]=], function() return #world.objectQuery(at(-20, -20), at(20, 20), { name = "woodencrate1" }) end }, -- 869
  { [=[world.objectQuery(base, 60, { name = "woodencrate1", order = "nearest" })[1] == ids.crate]=], [=[]=], function() return world.objectQuery(base, 60, { name = "woodencrate1", order = "nearest" })[1] == ids.crate end }, -- 870
  { [=[#world.objectQuery(base, 60, { name = "woodencrate1", withoutEntityId = ids.crate })]=], [=[]=], function() return #world.objectQuery(base, 60, { name = "woodencrate1", withoutEntityId = ids.crate }) end }, -- 871
  { [=[#world.entityQuery(base, 60, { includedTypes = { "object" }, name = "woodencrate1" })]=], [=[]=], function() return #world.entityQuery(base, 60, { includedTypes = { "object" }, name = "woodencrate1" }) end }, -- 872
  { [=[#world.entityQuery(base, 60, { includedTypes = { "monster" }, callScript = "x" })]=], [=[]=], function() return #world.entityQuery(base, 60, { includedTypes = { "monster" }, callScript = "x" }) end }, -- 873
  { [=[world.entityQuery(base, 60, { includedTypes = { "nothing" } })]=], [=[]=], function() return world.entityQuery(base, 60, { includedTypes = { "nothing" } }) end }, -- 874
  { [=[world.entityQuery(base, 60, { order = "nothing" })]=], [=[]=], function() return world.entityQuery(base, 60, { order = "nothing" }) end }, -- 875
  { [=[world.entityQuery(base, 60, { boundMode = "nothing" })]=], [=[]=], function() return world.entityQuery(base, 60, { boundMode = "nothing" }) end }, -- 876
  { [=[world.entityQuery(base)]=], [=[]=], function() return world.entityQuery(base) end }, -- 877
  { [=[world.entityQuery(base, -5)]=], [=[]=], function() return world.entityQuery(base, -5) end }, -- 878
  { [=[#world.entityLineQuery({ base[1], base[2] + 0.5 }, { base[1] + 12, base[2] + 0.5 }, { includedTypes = { "object" } })]=], [=[]=], function() return #world.entityLineQuery({ base[1], base[2] + 0.5 }, { base[1] + 12, base[2] + 0.5 }, { includedTypes = { "object" } }) end }, -- 879
  { [=[#world.objectLineQuery({ base[1], base[2] + 0.5 }, { base[1] + 12, base[2] + 0.5 })]=], [=[]=], function() return #world.objectLineQuery({ base[1], base[2] + 0.5 }, { base[1] + 12, base[2] + 0.5 }) end }, -- 880
  { [=[world.breakObject(ids.crate2, true)]=], [=[]=], function() return world.breakObject(ids.crate2, true) end }, -- 881
  { [=[world.entityExists(ids.crate2)]=], [=[]=], function() return world.entityExists(ids.crate2) end }, -- 882
  { [=[world.breakObject(987654, true)]=], [=[]=], function() return world.breakObject(987654, true) end }, -- 883
  { [=[world.spawnItem("nothing", base)]=], [=[]=], function() return world.spawnItem("nothing", base) end }, -- 884
  { [=[world.spawnItem("ironbar", { base[1], base[2] + 3 }, 3)]=], [=[~]=], function() return world.spawnItem("ironbar", { base[1], base[2] + 3 }, 3) end }, -- 885
  { [=[world.spawnItem({ name = "ironbar", count = 2, parameters = { p = 1 } }, { base[1], base[2] + 3 }, nil, nil, { 1, 2 }, 0.5)]=], [=[~]=], function() return world.spawnItem({ name = "ironbar", count = 2, parameters = { p = 1 } }, { base[1], base[2] + 3 }, nil, nil, { 1, 2 }, 0.5) end }, -- 886
  { [=[world.spawnItem("copperbar", { base[1], base[2] + 3 }, 7, { q = 2 })]=], [=[~]=], function() return world.spawnItem("copperbar", { base[1], base[2] + 3 }, 7, { q = 2 }) end }, -- 887
  { [=[#world.itemDropQuery(base, 20)]=], [=[]=], function() return #world.itemDropQuery(base, 20) end }, -- 888
  { [=[(function() local o = {} for _, id in ipairs(world.itemDropQuery(base, 20)) do o[#o + 1] = probe.show(world.itemDropItem(id), 0) .. world.entityName(id) end table.sort(o) return o end)()]=], [=[]=], function() return (function() local o = {} for _, id in ipairs(world.itemDropQuery(base, 20)) do o[#o + 1] = probe.show(world.itemDropItem(id), 0) .. world.entityName(id) end table.sort(o) return o end)() end }, -- 889
  { [=[world.itemDropItem(ids.crate)]=], [=[]=], function() return world.itemDropItem(ids.crate) end }, -- 890
  { [=[world.itemDropItem(987654)]=], [=[]=], function() return world.itemDropItem(987654) end }, -- 891
  { [=[(function() local id = world.itemDropQuery(base, 20, { order = "nearest" })[1] ids.drop = id return world.entityType(id), world.entityHealth(id), world.entityDamageTeam(id), world.entityUniqueId(id), world.entityTypeName(id) end)()]=], [=[]=], function() return (function() local id = world.itemDropQuery(base, 20, { order = "nearest" })[1] ids.drop = id return world.entityType(id), world.entityHealth(id), world.entityDamageTeam(id), world.entityUniqueId(id), world.entityTypeName(id) end)() end }, -- 892
  { [=[world.takeItemDrop(987654)]=], [=[]=], function() return world.takeItemDrop(987654) end }, -- 893
  { [=[world.takeItemDrop(ids.crate)]=], [=[]=], function() return world.takeItemDrop(ids.crate) end }, -- 894
  { [=[type(world.takeItemDrop(ids.drop))]=], [=[]=], function() return type(world.takeItemDrop(ids.drop)) end }, -- 895
  { [=[world.takeItemDrop(ids.drop)]=], [=[]=], function() return world.takeItemDrop(ids.drop) end }, -- 896
  { [=[#world.spawnTreasure({ base[1], base[2] + 3 }, "money", 3, 5)]=], [=[]=], function() return #world.spawnTreasure({ base[1], base[2] + 3 }, "money", 3, 5) end }, -- 897
  { [=[#world.spawnTreasure({ base[1], base[2] + 3 }, "nothing", 3, 5)]=], [=[]=], function() return #world.spawnTreasure({ base[1], base[2] + 3 }, "nothing", 3, 5) end }, -- 898
  { [=[world.spawnMonster("poptop", { base[1] - 10, base[2] + 2 }, { level = 3, seed = 5 })]=], [=[~]=], function() return world.spawnMonster("poptop", { base[1] - 10, base[2] + 2 }, { level = 3, seed = 5 }) end }, -- 899
  { [=[world.spawnMonster("nothing", base)]=], [=[]=], function() return world.spawnMonster("nothing", base) end }, -- 900
  { [=[world.spawnNpc(base, "human", "nothing", 1)]=], [=[]=], function() return world.spawnNpc(base, "human", "nothing", 1) end }, -- 901
  { [=[world.spawnNpc(base, "nothing", "villager", 1)]=], [=[]=], function() return world.spawnNpc(base, "nothing", "villager", 1) end }, -- 902
  { [=[world.spawnStagehand(base, "nothing")]=], [=[]=], function() return world.spawnStagehand(base, "nothing") end }, -- 903
  { [=[world.spawnVehicle("nothing", base)]=], [=[]=], function() return world.spawnVehicle("nothing", base) end }, -- 904
  { [=[world.spawnProjectile("nothing", base)]=], [=[]=], function() return world.spawnProjectile("nothing", base) end }, -- 905
  { [=[world.spawnProjectile("bullet-1", { base[1], base[2] + 5 }, entity.id(), { 1, 0 }, false, { speed = 1, power = 5, timeToLive = 5 })]=], [=[~]=], function() return world.spawnProjectile("bullet-1", { base[1], base[2] + 5 }, entity.id(), { 1, 0 }, false, { speed = 1, power = 5, timeToLive = 5 }) end }, -- 906
  { [=[#world.entityQuery(base, 20, { includedTypes = { "projectile" } })]=], [=[]=], function() return #world.entityQuery(base, 20, { includedTypes = { "projectile" } }) end }, -- 907
  { [=[#world.monsterQuery(base, 30)]=], [=[]=], function() return #world.monsterQuery(base, 30) end }, -- 908
  { [=[ids.monster = world.monsterQuery(base, 30, { order = "nearest" })[1]]=], [=[!]=], function() ids.monster = world.monsterQuery(base, 30, { order = "nearest" })[1] end }, -- 909
  { [=[world.entityName(ids.monster)]=], [=[]=], function() return world.entityName(ids.monster) end }, -- 910
  { [=[world.entityTypeName(ids.monster)]=], [=[]=], function() return world.entityTypeName(ids.monster) end }, -- 911
  { [=[world.monsterType(ids.monster)]=], [=[]=], function() return world.monsterType(ids.monster) end }, -- 912
  { [=[world.entityHealth(ids.monster)]=], [=[]=], function() return world.entityHealth(ids.monster) end }, -- 913
  { [=[world.entityDamageTeam(ids.monster)]=], [=[]=], function() return world.entityDamageTeam(ids.monster) end }, -- 914
  { [=[world.entityAggressive(ids.monster)]=], [=[]=], function() return world.entityAggressive(ids.monster) end }, -- 915
  { [=[world.isMonster(ids.monster)]=], [=[]=], function() return world.isMonster(ids.monster) end }, -- 916
  { [=[world.isMonster(ids.monster, true)]=], [=[]=], function() return world.isMonster(ids.monster, true) end }, -- 917
  { [=[world.isMonster(ids.monster, false)]=], [=[]=], function() return world.isMonster(ids.monster, false) end }, -- 918
  { [=[world.isNpc(ids.monster)]=], [=[]=], function() return world.isNpc(ids.monster) end }, -- 919
  { [=[world.entityDescription(ids.monster)]=], [=[]=], function() return world.entityDescription(ids.monster) end }, -- 920
  { [=[world.entityPortrait(ids.monster, "full")]=], [=[]=], function() return world.entityPortrait(ids.monster, "full") end }, -- 921
  { [=[world.entityMetaBoundBox(ids.monster)]=], [=[]=], function() return world.entityMetaBoundBox(ids.monster) end }, -- 922
  { [=[world.entityVelocity(ids.monster)]=], [=[]=], function() return world.entityVelocity(ids.monster) end }, -- 923
  { [=[world.entityUniqueId(ids.monster)]=], [=[]=], function() return world.entityUniqueId(ids.monster) end }, -- 924
  { [=[world.entityCanDamage(ids.monster, ids.monster)]=], [=[]=], function() return world.entityCanDamage(ids.monster, ids.monster) end }, -- 925
  { [=[world.entityHandItem(ids.monster, "primary")]=], [=[]=], function() return world.entityHandItem(ids.monster, "primary") end }, -- 926
  { [=[world.entityGender(ids.monster)]=], [=[]=], function() return world.entityGender(ids.monster) end }, -- 927
  { [=[world.setUniqueId(ids.monster, "luaprobe-monster")]=], [=[]=], function() return world.setUniqueId(ids.monster, "luaprobe-monster") end }, -- 928
  { [=[world.entityUniqueId(ids.monster)  #2]=], [=[]=], function() return world.entityUniqueId(ids.monster) end }, -- 929
  { [=[world.loadUniqueEntity("luaprobe-monster") == ids.monster]=], [=[]=], function() return world.loadUniqueEntity("luaprobe-monster") == ids.monster end }, -- 930
  { [=[world.setUniqueId(ids.monster, nil)]=], [=[]=], function() return world.setUniqueId(ids.monster, nil) end }, -- 931
  { [=[world.entityUniqueId(ids.monster)  #3]=], [=[]=], function() return world.entityUniqueId(ids.monster) end }, -- 932
  { [=[world.setUniqueId(987654, "a")]=], [=[]=], function() return world.setUniqueId(987654, "a") end }, -- 933
  { [=[world.callScriptedEntity(ids.monster, "config.getParameter", "level")]=], [=[]=], function() return world.callScriptedEntity(ids.monster, "config.getParameter", "level") end }, -- 934
  { [=[world.callScriptedEntity(ids.monster, "nothing")]=], [=[]=], function() return world.callScriptedEntity(ids.monster, "nothing") end }, -- 935
  { [=[world.callScriptedEntity(ids.monster, "mcontroller.mass")]=], [=[]=], function() return world.callScriptedEntity(ids.monster, "mcontroller.mass") end }, -- 936
  { [=[world.callScriptedEntity(ids.monster, "monster.type")]=], [=[]=], function() return world.callScriptedEntity(ids.monster, "monster.type") end }, -- 937
  { [=[world.callScriptedEntity(ids.monster, "error", "x")]=], [=[]=], function() return world.callScriptedEntity(ids.monster, "error", "x") end }, -- 938
  { [=[world.spawnNpc({ base[1] - 5, base[2] + 3 }, "human", "villager", 2, 5, { identity = { name = "Probe" }, scriptConfig = { probeValue = { 1, 2 } } })]=], [=[~]=], function() return world.spawnNpc({ base[1] - 5, base[2] + 3 }, "human", "villager", 2, 5, { identity = { name = "Probe" }, scriptConfig = { probeValue = { 1, 2 } } }) end }, -- 939
  { [=[ids.npc = world.npcQuery(base, 30, { order = "nearest" })[1]]=], [=[!]=], function() ids.npc = world.npcQuery(base, 30, { order = "nearest" })[1] end }, -- 940
  { [=[world.entityName(ids.npc)]=], [=[]=], function() return world.entityName(ids.npc) end }, -- 941
  { [=[world.entityTypeName(ids.npc)]=], [=[]=], function() return world.entityTypeName(ids.npc) end }, -- 942
  { [=[world.npcType(ids.npc)]=], [=[]=], function() return world.npcType(ids.npc) end }, -- 943
  { [=[world.entitySpecies(ids.npc)]=], [=[]=], function() return world.entitySpecies(ids.npc) end }, -- 944
  { [=[world.entityGender(ids.npc)]=], [=[]=], function() return world.entityGender(ids.npc) end }, -- 945
  { [=[world.entityHealth(ids.npc)]=], [=[]=], function() return world.entityHealth(ids.npc) end }, -- 946
  { [=[world.entityDamageTeam(ids.npc)]=], [=[]=], function() return world.entityDamageTeam(ids.npc) end }, -- 947
  { [=[world.entityAggressive(ids.npc)]=], [=[]=], function() return world.entityAggressive(ids.npc) end }, -- 948
  { [=[world.isNpc(ids.npc)]=], [=[]=], function() return world.isNpc(ids.npc) end }, -- 949
  { [=[world.isNpc(ids.npc, 1)]=], [=[]=], function() return world.isNpc(ids.npc, 1) end }, -- 950
  { [=[world.isNpc(ids.npc, 2)]=], [=[]=], function() return world.isNpc(ids.npc, 2) end }, -- 951
  { [=[world.isMonster(ids.npc)]=], [=[]=], function() return world.isMonster(ids.npc) end }, -- 952
  { [=[world.entityDescription(ids.npc)]=], [=[]=], function() return world.entityDescription(ids.npc) end }, -- 953
  { [=[world.entityPortrait(ids.npc, "full")]=], [=[]=], function() return world.entityPortrait(ids.npc, "full") end }, -- 954
  { [=[world.entityPortrait(ids.npc, "nothing")]=], [=[]=], function() return world.entityPortrait(ids.npc, "nothing") end }, -- 955
  { [=[world.entityHandItem(ids.npc, "primary")]=], [=[]=], function() return world.entityHandItem(ids.npc, "primary") end }, -- 956
  { [=[world.entityHandItem(ids.npc, "alt")]=], [=[]=], function() return world.entityHandItem(ids.npc, "alt") end }, -- 957
  { [=[world.entityHandItem(ids.npc, "nothing")]=], [=[]=], function() return world.entityHandItem(ids.npc, "nothing") end }, -- 958
  { [=[world.entityHandItemDescriptor(ids.npc, "primary")]=], [=[]=], function() return world.entityHandItemDescriptor(ids.npc, "primary") end }, -- 959
  { [=[world.entityMetaBoundBox(ids.npc)]=], [=[]=], function() return world.entityMetaBoundBox(ids.npc) end }, -- 960
  { [=[world.getNpcScriptParameter(ids.npc, "probeValue")]=], [=[]=], function() return world.getNpcScriptParameter(ids.npc, "probeValue") end }, -- 961
  { [=[world.getNpcScriptParameter(ids.npc, "nothing", 5)]=], [=[]=], function() return world.getNpcScriptParameter(ids.npc, "nothing", 5) end }, -- 962
  { [=[world.getObjectParameter(ids.npc, "a", 5)]=], [=[]=], function() return world.getObjectParameter(ids.npc, "a", 5) end }, -- 963
  { [=[world.entityCanDamage(ids.monster, ids.npc)]=], [=[]=], function() return world.entityCanDamage(ids.monster, ids.npc) end }, -- 964
  { [=[world.entityCanDamage(ids.npc, ids.monster)]=], [=[]=], function() return world.entityCanDamage(ids.npc, ids.monster) end }, -- 965
  { [=[world.entityHasCountOfItem(ids.npc, "money")]=], [=[]=], function() return world.entityHasCountOfItem(ids.npc, "money") end }, -- 966
  { [=[(function() local p = world.sendEntityMessage(987654, "x") return p:finished(), p:succeeded(), p:error(), p:result() end)()]=], [=[]=], function() return (function() local p = world.sendEntityMessage(987654, "x") return p:finished(), p:succeeded(), p:error(), p:result() end)() end }, -- 967
  { [=[(function() local p = world.sendEntityMessage("luaprobe-nothing", "x") return p:finished(), p:succeeded(), p:result() end)()]=], [=[]=], function() return (function() local p = world.sendEntityMessage("luaprobe-nothing", "x") return p:finished(), p:succeeded(), p:result() end)() end }, -- 968
  { [=[(function() local p = world.sendEntityMessage(ids.crate, "x") return p:finished(), p:succeeded(), p:error(), p:result() end)()]=], [=[]=], function() return (function() local p = world.sendEntityMessage(ids.crate, "x") return p:finished(), p:succeeded(), p:error(), p:result() end)() end }, -- 969
  { [=[(function() local p = world.sendEntityMessage(ids.monster, "nothing", 1) return p:finished(), p:succeeded(), p:error(), p:result() end)()]=], [=[]=], function() return (function() local p = world.sendEntityMessage(ids.monster, "nothing", 1) return p:finished(), p:succeeded(), p:error(), p:result() end)() end }, -- 970
  { [=[world.sendEntityMessage(nil, "x")]=], [=[]=], function() return world.sendEntityMessage(nil, "x") end }, -- 971
  { [=[world.sendEntityMessage(ids.monster)]=], [=[]=], function() return world.sendEntityMessage(ids.monster) end }, -- 972
  { [=[world.sendEntityMessage(ids.monster, "x", function() end)]=], [=[]=], function() return world.sendEntityMessage(ids.monster, "x", function() end) end }, -- 973
  { [=[(function() local p = world.findUniqueEntity("luaprobe-nothing") return p:finished(), p:succeeded() end)()]=], [=[]=], function() return (function() local p = world.findUniqueEntity("luaprobe-nothing") return p:finished(), p:succeeded() end)() end }, -- 974
  { [=[#world.playerQuery(base, 200)]=], [=[]=], function() return #world.playerQuery(base, 200) end }, -- 975
  { [=[(function() local id = world.players()[1] return world.entityType(id), world.entitySpecies(id), world.entityDamageTeam(id), world.entityTypeName(id), world.entityMetaBoundBox(id), world.entityPortrait(id, "head") ~= nil end)()]=], [=[]=], function() return (function() local id = world.players()[1] return world.entityType(id), world.entitySpecies(id), world.entityDamageTeam(id), world.entityTypeName(id), world.entityMetaBoundBox(id), world.entityPortrait(id, "head") ~= nil end)() end }, -- 976
  { [=[(function() local id = world.players()[1] return world.entityHandItem(id, "primary"), world.entityHandItemDescriptor(id, "primary"), world.entityHandItem(id, "alt"), world.entityCurrency(id, "money"), world.entityHasCountOfItem(id, "money") end)()]=], [=[]=], function() return (function() local id = world.players()[1] return world.entityHandItem(id, "primary"), world.entityHandItemDescriptor(id, "primary"), world.entityHandItem(id, "alt"), world.entityCurrency(id, "money"), world.entityHasCountOfItem(id, "money") end)() end }, -- 977
  { [=[#world.loungeableQuery(base, 20)]=], [=[]=], function() return #world.loungeableQuery(base, 20) end }, -- 978
  { [=[#world.npcLineQuery({ base[1] - 14, base[2] + 1 }, { base[1] + 14, base[2] + 1 })]=], [=[]=], function() return #world.npcLineQuery({ base[1] - 14, base[2] + 1 }, { base[1] + 14, base[2] + 1 }) end }, -- 979
}
probeCases.entity = {
  { [=[entity.id()]=], [=[~]=], function() return entity.id() end }, -- 982
  { [=[entity.entityType()]=], [=[]=], function() return entity.entityType() end }, -- 983
  { [=[entity.uniqueId()]=], [=[]=], function() return entity.uniqueId() end }, -- 984
  { [=[entity.persistent()]=], [=[]=], function() return entity.persistent() end }, -- 985
  { [=[entity.damageTeam()]=], [=[]=], function() return entity.damageTeam() end }, -- 986
  { [=[entity.isValidTarget(987654)]=], [=[]=], function() return entity.isValidTarget(987654) end }, -- 987
  { [=[entity.isValidTarget(entity.id())]=], [=[]=], function() return entity.isValidTarget(entity.id()) end }, -- 988
  { [=[entity.distanceToEntity(entity.id())]=], [=[]=], function() return entity.distanceToEntity(entity.id()) end }, -- 989
  { [=[entity.distanceToEntity(987654)]=], [=[]=], function() return entity.distanceToEntity(987654) end }, -- 990
  { [=[entity.entityInSight(entity.id())]=], [=[]=], function() return entity.entityInSight(entity.id()) end }, -- 991
  { [=[entity.entityInSight(987654)]=], [=[]=], function() return entity.entityInSight(987654) end }, -- 992
}
probeCases.config = {
  { [=[config.getParameter("probe")]=], [=[]=], function() return config.getParameter("probe") end }, -- 995
  { [=[config.getParameter("probe.list[1]")]=], [=[]=], function() return config.getParameter("probe.list[1]") end }, -- 996
  { [=[config.getParameter("probe.map.x")]=], [=[]=], function() return config.getParameter("probe.map.x") end }, -- 997
  { [=[config.getParameter("probe.nothing")]=], [=[]=], function() return config.getParameter("probe.nothing") end }, -- 998
  { [=[config.getParameter("probe.nothing", 5)]=], [=[]=], function() return config.getParameter("probe.nothing", 5) end }, -- 999
  { [=[config.getParameter("probe.nullValue", 5)]=], [=[]=], function() return config.getParameter("probe.nullValue", 5) end }, -- 1000
  { [=[config.getParameter("nothing")]=], [=[]=], function() return config.getParameter("nothing") end }, -- 1001
  { [=[config.getParameter("nothing", { 1, 2 })]=], [=[]=], function() return config.getParameter("nothing", { 1, 2 }) end }, -- 1002
  { [=[config.getParameter("probe.list[9]", "d")]=], [=[]=], function() return config.getParameter("probe.list[9]", "d") end }, -- 1003
  { [=[config.getParameter("")]=], [=[]=], function() return config.getParameter("") end }, -- 1004
  { [=[config.getParameter("probe.int")]=], [=[]=], function() return config.getParameter("probe.int") end }, -- 1005
  { [=[config.getParameter("probe.float")]=], [=[]=], function() return config.getParameter("probe.float") end }, -- 1006
}
probeCases.mcontroller = {
  { [=[mcontroller.mass()]=], [=[]=], function() return mcontroller.mass() end }, -- 1009
  { [=[mcontroller.collisionPoly()]=], [=[]=], function() return mcontroller.collisionPoly() end }, -- 1010
  { [=[mcontroller.collisionBody() ~= nil]=], [=[]=], function() return mcontroller.collisionBody() ~= nil end }, -- 1011
  { [=[mcontroller.boundBox()]=], [=[]=], function() return mcontroller.boundBox() end }, -- 1012
  { [=[mcontroller.localBoundBox()]=], [=[]=], function() return mcontroller.localBoundBox() end }, -- 1013
  { [=[mcontroller.velocity()]=], [=[]=], function() return mcontroller.velocity() end }, -- 1014
  { [=[mcontroller.rotation()]=], [=[]=], function() return mcontroller.rotation() end }, -- 1015
  { [=[mcontroller.isColliding()]=], [=[]=], function() return mcontroller.isColliding() end }, -- 1016
  { [=[mcontroller.isNullColliding()]=], [=[]=], function() return mcontroller.isNullColliding() end }, -- 1017
  { [=[mcontroller.isCollisionStuck()]=], [=[]=], function() return mcontroller.isCollisionStuck() end }, -- 1018
  { [=[mcontroller.stickingDirection()]=], [=[]=], function() return mcontroller.stickingDirection() end }, -- 1019
  { [=[mcontroller.liquidPercentage()]=], [=[]=], function() return mcontroller.liquidPercentage() end }, -- 1020
  { [=[mcontroller.liquidId()]=], [=[]=], function() return mcontroller.liquidId() end }, -- 1021
  { [=[mcontroller.onGround()]=], [=[]=], function() return mcontroller.onGround() end }, -- 1022
  { [=[mcontroller.zeroG()]=], [=[]=], function() return mcontroller.zeroG() end }, -- 1023
  { [=[mcontroller.atWorldLimit()]=], [=[]=], function() return mcontroller.atWorldLimit() end }, -- 1024
  { [=[mcontroller.atWorldLimit(true)]=], [=[]=], function() return mcontroller.atWorldLimit(true) end }, -- 1025
  { [=[mcontroller.setVelocity({ 3, 4 })]=], [=[!]=], function() mcontroller.setVelocity({ 3, 4 }) end }, -- 1026
  { [=[mcontroller.velocity()  #2]=], [=[]=], function() return mcontroller.velocity() end }, -- 1027
  { [=[mcontroller.xVelocity()]=], [=[]=], function() return mcontroller.xVelocity() end }, -- 1028
  { [=[mcontroller.yVelocity()]=], [=[]=], function() return mcontroller.yVelocity() end }, -- 1029
  { [=[mcontroller.addMomentum({ 1, 1 })]=], [=[!]=], function() mcontroller.addMomentum({ 1, 1 }) end }, -- 1030
  { [=[mcontroller.velocity()  #3]=], [=[]=], function() return mcontroller.velocity() end }, -- 1031
  { [=[mcontroller.setXVelocity(2)]=], [=[!]=], function() mcontroller.setXVelocity(2) end }, -- 1032
  { [=[mcontroller.setYVelocity(-2)]=], [=[!]=], function() mcontroller.setYVelocity(-2) end }, -- 1033
  { [=[mcontroller.velocity()  #4]=], [=[]=], function() return mcontroller.velocity() end }, -- 1034
  { [=[mcontroller.setVelocity({ 0, 0 })]=], [=[!]=], function() mcontroller.setVelocity({ 0, 0 }) end }, -- 1035
  { [=[mcontroller.setRotation(0.5)]=], [=[!]=], function() mcontroller.setRotation(0.5) end }, -- 1036
  { [=[mcontroller.rotation()  #2]=], [=[]=], function() return mcontroller.rotation() end }, -- 1037
  { [=[mcontroller.rotate(0.25)]=], [=[!]=], function() mcontroller.rotate(0.25) end }, -- 1038
  { [=[mcontroller.rotation()  #3]=], [=[]=], function() return mcontroller.rotation() end }, -- 1039
  { [=[mcontroller.boundBox()[1] - mcontroller.xPosition()]=], [=[]=], function() return mcontroller.boundBox()[1] - mcontroller.xPosition() end }, -- 1040
  { [=[mcontroller.setRotation(0)]=], [=[!]=], function() mcontroller.setRotation(0) end }, -- 1041
  { [=[mcontroller.position()[1] == mcontroller.xPosition()]=], [=[]=], function() return mcontroller.position()[1] == mcontroller.xPosition() end }, -- 1042
  { [=[(function() local p = mcontroller.position() mcontroller.translate({ 1, 0.5 }) local q = mcontroller.position() mcontroller.setPosition(p) return q[1] - p[1], q[2] - p[2] end)()]=], [=[]=], function() return (function() local p = mcontroller.position() mcontroller.translate({ 1, 0.5 }) local q = mcontroller.position() mcontroller.setPosition(p) return q[1] - p[1], q[2] - p[2] end)() end }, -- 1043
  { [=[mcontroller.force({ 1, 0 })]=], [=[]=], function() return mcontroller.force({ 1, 0 }) end }, -- 1044
  { [=[mcontroller.accelerate({ 1, 0 })]=], [=[]=], function() return mcontroller.accelerate({ 1, 0 }) end }, -- 1045
  { [=[mcontroller.approachVelocity({ 1, 0 }, 5)]=], [=[]=], function() return mcontroller.approachVelocity({ 1, 0 }, 5) end }, -- 1046
  { [=[mcontroller.approachXVelocity(0, 5)]=], [=[]=], function() return mcontroller.approachXVelocity(0, 5) end }, -- 1047
  { [=[mcontroller.approachYVelocity(0, 5)]=], [=[]=], function() return mcontroller.approachYVelocity(0, 5) end }, -- 1048
  { [=[mcontroller.approachVelocityAlongAngle(0, 5, 5, true)]=], [=[]=], function() return mcontroller.approachVelocityAlongAngle(0, 5, 5, true) end }, -- 1049
  { [=[mcontroller.applyParameters({ mass = 7 })]=], [=[]=], function() return mcontroller.applyParameters({ mass = 7 }) end }, -- 1050
  { [=[mcontroller.mass()  #2]=], [=[]=], function() return mcontroller.mass() end }, -- 1051
  { [=[mcontroller.parameters and mcontroller.parameters()]=], [=[]=], function() return mcontroller.parameters and mcontroller.parameters() end }, -- 1052
  { [=[mcontroller.applyParameters({ nothing = 7 })]=], [=[]=], function() return mcontroller.applyParameters({ nothing = 7 }) end }, -- 1053
  { [=[mcontroller.applyParameters("x")]=], [=[]=], function() return mcontroller.applyParameters("x") end }, -- 1054
  { [=[mcontroller.resetParameters({})]=], [=[]=], function() return mcontroller.resetParameters({}) end }, -- 1055
}
probeCases.status = {
  { [=[status.statusProperty("a")]=], [=[]=], function() return status.statusProperty("a") end }, -- 1058
  { [=[status.statusProperty("a", 5)]=], [=[]=], function() return status.statusProperty("a", 5) end }, -- 1059
  { [=[status.setStatusProperty("a", { 1, x = 2 })]=], [=[!]=], function() status.setStatusProperty("a", { 1, x = 2 }) end }, -- 1060
  { [=[status.setStatusProperty("a", { 1, 2 })]=], [=[]=], function() return status.setStatusProperty("a", { 1, 2 }) end }, -- 1061
  { [=[status.statusProperty("a")  #2]=], [=[]=], function() return status.statusProperty("a") end }, -- 1062
  { [=[status.setStatusProperty("a", nil)]=], [=[]=], function() return status.setStatusProperty("a", nil) end }, -- 1063
  { [=[status.statusProperty("a", "gone")]=], [=[]=], function() return status.statusProperty("a", "gone") end }, -- 1064
  { [=[status.stat("maxHealth")]=], [=[]=], function() return status.stat("maxHealth") end }, -- 1065
  { [=[status.stat("nothing")]=], [=[]=], function() return status.stat("nothing") end }, -- 1066
  { [=[status.stat("protection")]=], [=[]=], function() return status.stat("protection") end }, -- 1067
  { [=[status.statPositive("maxHealth")]=], [=[]=], function() return status.statPositive("maxHealth") end }, -- 1068
  { [=[status.statPositive("nothing")]=], [=[]=], function() return status.statPositive("nothing") end }, -- 1069
  { [=[(function() local t = status.resourceNames() table.sort(t) return t end)()]=], [=[]=], function() return (function() local t = status.resourceNames() table.sort(t) return t end)() end }, -- 1070
  { [=[status.isResource("health")]=], [=[]=], function() return status.isResource("health") end }, -- 1071
  { [=[status.isResource("nothing")]=], [=[]=], function() return status.isResource("nothing") end }, -- 1072
  { [=[status.resource("health")]=], [=[]=], function() return status.resource("health") end }, -- 1073
  { [=[status.resource("nothing")]=], [=[]=], function() return status.resource("nothing") end }, -- 1074
  { [=[status.resourcePositive("health")]=], [=[]=], function() return status.resourcePositive("health") end }, -- 1075
  { [=[status.resourceMax("health")]=], [=[]=], function() return status.resourceMax("health") end }, -- 1076
  { [=[status.resourceMax("nothing")]=], [=[]=], function() return status.resourceMax("nothing") end }, -- 1077
  { [=[status.resourcePercentage("health")]=], [=[]=], function() return status.resourcePercentage("health") end }, -- 1078
  { [=[status.resourceLocked("health")]=], [=[]=], function() return status.resourceLocked("health") end }, -- 1079
  { [=[status.setResource("health", 5)]=], [=[]=], function() return status.setResource("health", 5) end }, -- 1080
  { [=[status.resource("health")  #2]=], [=[]=], function() return status.resource("health") end }, -- 1081
  { [=[status.setResource("health", 99999)]=], [=[]=], function() return status.setResource("health", 99999) end }, -- 1082
  { [=[status.resource("health") == status.resourceMax("health")]=], [=[]=], function() return status.resource("health") == status.resourceMax("health") end }, -- 1083
  { [=[status.modifyResource("health", -3)]=], [=[]=], function() return status.modifyResource("health", -3) end }, -- 1084
  { [=[status.resourceMax("health") - status.resource("health")]=], [=[]=], function() return status.resourceMax("health") - status.resource("health") end }, -- 1085
  { [=[status.giveResource("health", 10)]=], [=[]=], function() return status.giveResource("health", 10) end }, -- 1086
  { [=[status.giveResource("nothing", 10)]=], [=[]=], function() return status.giveResource("nothing", 10) end }, -- 1087
  { [=[status.consumeResource("health", 1)]=], [=[]=], function() return status.consumeResource("health", 1) end }, -- 1088
  { [=[status.consumeResource("health", 99999)]=], [=[]=], function() return status.consumeResource("health", 99999) end }, -- 1089
  { [=[status.consumeResource("health", -1)]=], [=[]=], function() return status.consumeResource("health", -1) end }, -- 1090
  { [=[status.setResourcePercentage("health", 0.5)]=], [=[]=], function() return status.setResourcePercentage("health", 0.5) end }, -- 1091
  { [=[status.resourcePercentage("health")  #2]=], [=[]=], function() return status.resourcePercentage("health") end }, -- 1092
  { [=[status.modifyResourcePercentage("health", 0.25)]=], [=[]=], function() return status.modifyResourcePercentage("health", 0.25) end }, -- 1093
  { [=[status.resourcePercentage("health")  #3]=], [=[]=], function() return status.resourcePercentage("health") end }, -- 1094
  { [=[status.setResourceLocked("health", true)]=], [=[]=], function() return status.setResourceLocked("health", true) end }, -- 1095
  { [=[status.consumeResource("health", 1)  #2]=], [=[]=], function() return status.consumeResource("health", 1) end }, -- 1096
  { [=[status.setResourceLocked("health", false)]=], [=[]=], function() return status.setResourceLocked("health", false) end }, -- 1097
  { [=[status.setResource("nothing", 5)]=], [=[]=], function() return status.setResource("nothing", 5) end }, -- 1098
  { [=[status.resetResource("health")]=], [=[]=], function() return status.resetResource("health") end }, -- 1099
  { [=[status.resourcePercentage("health")  #4]=], [=[]=], function() return status.resourcePercentage("health") end }, -- 1100
  { [=[status.resetAllResources()]=], [=[]=], function() return status.resetAllResources() end }, -- 1101
  { [=[status.getPersistentEffects("probe")]=], [=[]=], function() return status.getPersistentEffects("probe") end }, -- 1102
  { [=[status.setPersistentEffects("probe", { { stat = "maxHealth", amount = 10 } })]=], [=[]=], function() return status.setPersistentEffects("probe", { { stat = "maxHealth", amount = 10 } }) end }, -- 1103
  { [=[status.getPersistentEffects("probe")  #2]=], [=[]=], function() return status.getPersistentEffects("probe") end }, -- 1104
  { [=[status.addPersistentEffect("probe", { stat = "protection", amount = 5 })]=], [=[]=], function() return status.addPersistentEffect("probe", { stat = "protection", amount = 5 }) end }, -- 1105
  { [=[status.addPersistentEffects("probe", { { stat = "maxHealth", effectiveMultiplier = 2 }, "burning" })]=], [=[]=], function() return status.addPersistentEffects("probe", { { stat = "maxHealth", effectiveMultiplier = 2 }, "burning" }) end }, -- 1106
  { [=[status.getPersistentEffects("probe")  #3]=], [=[]=], function() return status.getPersistentEffects("probe") end }, -- 1107
  { [=[status.stat("protection")  #2]=], [=[]=], function() return status.stat("protection") end }, -- 1108
  { [=[status.stat("maxHealth")  #2]=], [=[]=], function() return status.stat("maxHealth") end }, -- 1109
  { [=[status.clearPersistentEffects("probe")]=], [=[]=], function() return status.clearPersistentEffects("probe") end }, -- 1110
  { [=[status.stat("maxHealth")  #3]=], [=[]=], function() return status.stat("maxHealth") end }, -- 1111
  { [=[status.getPersistentEffects("probe")  #4]=], [=[]=], function() return status.getPersistentEffects("probe") end }, -- 1112
  { [=[status.addPersistentEffect("probe", { stat = "x" })]=], [=[]=], function() return status.addPersistentEffect("probe", { stat = "x" }) end }, -- 1113
  { [=[status.addPersistentEffect("probe", "nothing")]=], [=[]=], function() return status.addPersistentEffect("probe", "nothing") end }, -- 1114
  { [=[status.clearPersistentEffects("probe")  #2]=], [=[]=], function() return status.clearPersistentEffects("probe") end }, -- 1115
  { [=[status.addEphemeralEffect("electrified", 5)]=], [=[]=], function() return status.addEphemeralEffect("electrified", 5) end }, -- 1116
  { [=[status.addEphemeralEffect("nothing", 5)]=], [=[]=], function() return status.addEphemeralEffect("nothing", 5) end }, -- 1117
  { [=[status.addEphemeralEffects({ "slow", { effect = "melting", duration = 3 } })]=], [=[]=], function() return status.addEphemeralEffects({ "slow", { effect = "melting", duration = 3 } }) end }, -- 1118
  { [=[(function() local t = status.activeUniqueStatusEffectSummary() table.sort(t, function(a, b) return a[1] < b[1] end) return t end)()]=], [=[]=], function() return (function() local t = status.activeUniqueStatusEffectSummary() table.sort(t, function(a, b) return a[1] < b[1] end) return t end)() end }, -- 1119
  { [=[status.uniqueStatusEffectActive("electrified")]=], [=[]=], function() return status.uniqueStatusEffectActive("electrified") end }, -- 1120
  { [=[status.uniqueStatusEffectActive("nothing")]=], [=[]=], function() return status.uniqueStatusEffectActive("nothing") end }, -- 1121
  { [=[status.removeEphemeralEffect("electrified")]=], [=[]=], function() return status.removeEphemeralEffect("electrified") end }, -- 1122
  { [=[status.removeEphemeralEffect("nothing")]=], [=[]=], function() return status.removeEphemeralEffect("nothing") end }, -- 1123
  { [=[status.clearEphemeralEffects()]=], [=[]=], function() return status.clearEphemeralEffects() end }, -- 1124
  { [=[status.activeUniqueStatusEffectSummary()]=], [=[]=], function() return status.activeUniqueStatusEffectSummary() end }, -- 1125
  { [=[status.primaryDirectives()]=], [=[]=], function() return status.primaryDirectives() end }, -- 1126
  { [=[status.setPrimaryDirectives("?scale=2")]=], [=[]=], function() return status.setPrimaryDirectives("?scale=2") end }, -- 1127
  { [=[status.primaryDirectives()  #2]=], [=[]=], function() return status.primaryDirectives() end }, -- 1128
  { [=[status.setPrimaryDirectives()]=], [=[]=], function() return status.setPrimaryDirectives() end }, -- 1129
  { [=[status.primaryDirectives()  #3]=], [=[]=], function() return status.primaryDirectives() end }, -- 1130
  { [=[status.damageTakenSince(0)]=], [=[~]=], function() return status.damageTakenSince(0) end }, -- 1131
  { [=[status.inflictedDamageSince(0)]=], [=[~]=], function() return status.inflictedDamageSince(0) end }, -- 1132
  { [=[status.inflictedHitsSince(0)]=], [=[~]=], function() return status.inflictedHitsSince(0) end }, -- 1133
  { [=[status.damageTakenSince()]=], [=[]=], function() return status.damageTakenSince() end }, -- 1134
  { [=[status.inflictedHitsSince()]=], [=[]=], function() return status.inflictedHitsSince() end }, -- 1135
}
probeCases.animator = {
  { [=[animator.animationState("body")]=], [=[]=], function() return animator.animationState("body") end }, -- 1138
  { [=[animator.animationState("nothing")]=], [=[]=], function() return animator.animationState("nothing") end }, -- 1139
  { [=[animator.setAnimationState("body", "on")]=], [=[]=], function() return animator.setAnimationState("body", "on") end }, -- 1140
  { [=[animator.setAnimationState("body", "on")  #2]=], [=[]=], function() return animator.setAnimationState("body", "on") end }, -- 1141
  { [=[animator.setAnimationState("body", "on", true)]=], [=[]=], function() return animator.setAnimationState("body", "on", true) end }, -- 1142
  { [=[animator.setAnimationState("nothing", "on")]=], [=[]=], function() return animator.setAnimationState("nothing", "on") end }, -- 1143
  { [=[animator.animationState("body")  #2]=], [=[]=], function() return animator.animationState("body") end }, -- 1144
  { [=[animator.animationStateProperty("body", "value")]=], [=[]=], function() return animator.animationStateProperty("body", "value") end }, -- 1145
  { [=[animator.animationStateProperty("body", "nothing")]=], [=[]=], function() return animator.animationStateProperty("body", "nothing") end }, -- 1146
  { [=[animator.setAnimationState("body", "off")]=], [=[]=], function() return animator.setAnimationState("body", "off") end }, -- 1147
  { [=[animator.animationStateProperty("body", "value")  #2]=], [=[]=], function() return animator.animationStateProperty("body", "value") end }, -- 1148
  { [=[animator.setGlobalTag("a", "b")]=], [=[]=], function() return animator.setGlobalTag("a", "b") end }, -- 1149
  { [=[animator.setGlobalTag("a", 5)]=], [=[]=], function() return animator.setGlobalTag("a", 5) end }, -- 1150
  { [=[animator.setGlobalTag("a", 1.5)]=], [=[]=], function() return animator.setGlobalTag("a", 1.5) end }, -- 1151
  { [=[animator.setGlobalTag("a", nil)]=], [=[]=], function() return animator.setGlobalTag("a", nil) end }, -- 1152
  { [=[animator.setPartTag("body", "a", "b")]=], [=[]=], function() return animator.setPartTag("body", "a", "b") end }, -- 1153
  { [=[animator.setPartTag("nothing", "a", "b")]=], [=[]=], function() return animator.setPartTag("nothing", "a", "b") end }, -- 1154
  { [=[animator.setFlipped(true)]=], [=[]=], function() return animator.setFlipped(true) end }, -- 1155
  { [=[animator.partPoint("body", "tip")]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1156
  { [=[animator.partPoly("body", "area")]=], [=[]=], function() return animator.partPoly("body", "area") end }, -- 1157
  { [=[animator.partProperty("body", "tip")]=], [=[]=], function() return animator.partProperty("body", "tip") end }, -- 1158
  { [=[animator.setFlipped(true, 2)]=], [=[]=], function() return animator.setFlipped(true, 2) end }, -- 1159
  { [=[animator.partPoint("body", "tip")  #2]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1160
  { [=[animator.setFlipped(false)]=], [=[]=], function() return animator.setFlipped(false) end }, -- 1161
  { [=[animator.setFlipped()]=], [=[]=], function() return animator.setFlipped() end }, -- 1162
  { [=[animator.partPoint("body", "tip")  #3]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1163
  { [=[animator.partPoint("body", "nothing")]=], [=[]=], function() return animator.partPoint("body", "nothing") end }, -- 1164
  { [=[animator.partPoint("nothing", "tip")]=], [=[]=], function() return animator.partPoint("nothing", "tip") end }, -- 1165
  { [=[animator.partPoly("body", "nothing")]=], [=[]=], function() return animator.partPoly("body", "nothing") end }, -- 1166
  { [=[animator.partProperty("body", "nothing")]=], [=[]=], function() return animator.partProperty("body", "nothing") end }, -- 1167
  { [=[animator.partProperty("nothing", "tip")]=], [=[]=], function() return animator.partProperty("nothing", "tip") end }, -- 1168
  { [=[animator.transformPoint({ 1, 2 }, "body")]=], [=[]=], function() return animator.transformPoint({ 1, 2 }, "body") end }, -- 1169
  { [=[animator.transformPoly({ { 1, 2 }, { 3, 4 }, { 5, 7 } }, "body")]=], [=[]=], function() return animator.transformPoly({ { 1, 2 }, { 3, 4 }, { 5, 7 } }, "body") end }, -- 1170
  { [=[animator.transformPoint({ 1, 2 }, "nothing")]=], [=[]=], function() return animator.transformPoint({ 1, 2 }, "nothing") end }, -- 1171
  { [=[animator.hasTransformationGroup("group")]=], [=[]=], function() return animator.hasTransformationGroup("group") end }, -- 1172
  { [=[animator.hasTransformationGroup("nothing")]=], [=[]=], function() return animator.hasTransformationGroup("nothing") end }, -- 1173
  { [=[animator.translateTransformationGroup("group", { 1, 2 })]=], [=[]=], function() return animator.translateTransformationGroup("group", { 1, 2 }) end }, -- 1174
  { [=[animator.partPoint("body", "tip")  #4]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1175
  { [=[animator.rotateTransformationGroup("group", 0.5)]=], [=[]=], function() return animator.rotateTransformationGroup("group", 0.5) end }, -- 1176
  { [=[animator.partPoint("body", "tip")  #5]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1177
  { [=[animator.rotateTransformationGroup("group", 0.5, { 1, 1 })]=], [=[]=], function() return animator.rotateTransformationGroup("group", 0.5, { 1, 1 }) end }, -- 1178
  { [=[animator.partPoint("body", "tip")  #6]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1179
  { [=[animator.scaleTransformationGroup("group", 2)]=], [=[]=], function() return animator.scaleTransformationGroup("group", 2) end }, -- 1180
  { [=[animator.partPoint("body", "tip")  #7]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1181
  { [=[animator.scaleTransformationGroup("group", { 2, 3 }, { 1, 1 })]=], [=[]=], function() return animator.scaleTransformationGroup("group", { 2, 3 }, { 1, 1 }) end }, -- 1182
  { [=[animator.partPoint("body", "tip")  #8]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1183
  { [=[animator.scaleTransformationGroup("group", "x")]=], [=[]=], function() return animator.scaleTransformationGroup("group", "x") end }, -- 1184
  { [=[animator.transformTransformationGroup("group", 1, 2, 3, 4, 5, 6)]=], [=[]=], function() return animator.transformTransformationGroup("group", 1, 2, 3, 4, 5, 6) end }, -- 1185
  { [=[animator.partPoint("body", "tip")  #9]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1186
  { [=[animator.partPoly("body", "area")  #2]=], [=[]=], function() return animator.partPoly("body", "area") end }, -- 1187
  { [=[animator.resetTransformationGroup("group")]=], [=[]=], function() return animator.resetTransformationGroup("group") end }, -- 1188
  { [=[animator.partPoint("body", "tip")  #10]=], [=[]=], function() return animator.partPoint("body", "tip") end }, -- 1189
  { [=[animator.translateTransformationGroup("nothing", { 1, 2 })]=], [=[]=], function() return animator.translateTransformationGroup("nothing", { 1, 2 }) end }, -- 1190
  { [=[animator.rotateGroup("turn", 1, true)]=], [=[]=], function() return animator.rotateGroup("turn", 1, true) end }, -- 1191
  { [=[animator.currentRotationAngle("turn")]=], [=[]=], function() return animator.currentRotationAngle("turn") end }, -- 1192
  { [=[animator.rotateGroup("turn", 2)]=], [=[]=], function() return animator.rotateGroup("turn", 2) end }, -- 1193
  { [=[animator.rotateGroup("nothing", 1)]=], [=[]=], function() return animator.rotateGroup("nothing", 1) end }, -- 1194
  { [=[animator.currentRotationAngle("nothing")]=], [=[]=], function() return animator.currentRotationAngle("nothing") end }, -- 1195
  { [=[animator.partPoint("arm", "tip")]=], [=[]=], function() return animator.partPoint("arm", "tip") end }, -- 1196
  { [=[animator.setAnimationRate(2)]=], [=[]=], function() return animator.setAnimationRate(2) end }, -- 1197
  { [=[animator.setParticleEmitterActive("dust", true)]=], [=[]=], function() return animator.setParticleEmitterActive("dust", true) end }, -- 1198
  { [=[animator.setParticleEmitterActive("nothing", true)]=], [=[]=], function() return animator.setParticleEmitterActive("nothing", true) end }, -- 1199
  { [=[animator.setParticleEmitterEmissionRate("dust", 5)]=], [=[]=], function() return animator.setParticleEmitterEmissionRate("dust", 5) end }, -- 1200
  { [=[animator.setParticleEmitterBurstCount("dust", 5)]=], [=[]=], function() return animator.setParticleEmitterBurstCount("dust", 5) end }, -- 1201
  { [=[animator.setParticleEmitterBurstCount("dust", -5)]=], [=[]=], function() return animator.setParticleEmitterBurstCount("dust", -5) end }, -- 1202
  { [=[animator.setParticleEmitterOffsetRegion("dust", { 0, 0, 1, 1 })]=], [=[]=], function() return animator.setParticleEmitterOffsetRegion("dust", { 0, 0, 1, 1 }) end }, -- 1203
  { [=[animator.burstParticleEmitter("dust")]=], [=[]=], function() return animator.burstParticleEmitter("dust") end }, -- 1204
  { [=[animator.burstParticleEmitter("nothing")]=], [=[]=], function() return animator.burstParticleEmitter("nothing") end }, -- 1205
  { [=[animator.setLightActive("lamp", true)]=], [=[]=], function() return animator.setLightActive("lamp", true) end }, -- 1206
  { [=[animator.setLightActive("nothing", true)]=], [=[]=], function() return animator.setLightActive("nothing", true) end }, -- 1207
  { [=[animator.setLightPosition("lamp", { 1, 2 })]=], [=[]=], function() return animator.setLightPosition("lamp", { 1, 2 }) end }, -- 1208
  { [=[animator.setLightColor("lamp", { 1, 2, 3 })]=], [=[]=], function() return animator.setLightColor("lamp", { 1, 2, 3 }) end }, -- 1209
  { [=[animator.setLightColor("lamp", "red")]=], [=[]=], function() return animator.setLightColor("lamp", "red") end }, -- 1210
  { [=[animator.setLightColor("lamp", "#ff0000")]=], [=[]=], function() return animator.setLightColor("lamp", "#ff0000") end }, -- 1211
  { [=[animator.setLightPointAngle("lamp", 5)]=], [=[]=], function() return animator.setLightPointAngle("lamp", 5) end }, -- 1212
  { [=[animator.hasSound("hum")]=], [=[]=], function() return animator.hasSound("hum") end }, -- 1213
  { [=[animator.hasSound("nothing")]=], [=[]=], function() return animator.hasSound("nothing") end }, -- 1214
  { [=[animator.setSoundPool("hum", { "/sfx/gun/ar1.ogg" })]=], [=[]=], function() return animator.setSoundPool("hum", { "/sfx/gun/ar1.ogg" }) end }, -- 1215
  { [=[animator.setSoundPosition("hum", { 1, 2 })]=], [=[]=], function() return animator.setSoundPosition("hum", { 1, 2 }) end }, -- 1216
  { [=[animator.playSound("hum")]=], [=[]=], function() return animator.playSound("hum") end }, -- 1217
  { [=[animator.playSound("hum", 2)]=], [=[]=], function() return animator.playSound("hum", 2) end }, -- 1218
  { [=[animator.playSound("nothing")]=], [=[]=], function() return animator.playSound("nothing") end }, -- 1219
  { [=[animator.setSoundVolume("hum", 0.5)]=], [=[]=], function() return animator.setSoundVolume("hum", 0.5) end }, -- 1220
  { [=[animator.setSoundVolume("hum", 0.5, 1)]=], [=[]=], function() return animator.setSoundVolume("hum", 0.5, 1) end }, -- 1221
  { [=[animator.setSoundPitch("hum", 0.5, 1)]=], [=[]=], function() return animator.setSoundPitch("hum", 0.5, 1) end }, -- 1222
  { [=[animator.stopAllSounds("hum")]=], [=[]=], function() return animator.stopAllSounds("hum") end }, -- 1223
  { [=[animator.stopAllSounds("nothing")]=], [=[]=], function() return animator.stopAllSounds("nothing") end }, -- 1224
  { [=[animator.setEffectActive("glow", true)]=], [=[]=], function() return animator.setEffectActive("glow", true) end }, -- 1225
  { [=[animator.setEffectActive("nothing", true)]=], [=[]=], function() return animator.setEffectActive("nothing", true) end }, -- 1226
}
probeCases.object = {
  { [=[object.name()]=], [=[]=], function() return object.name() end }, -- 1229
  { [=[object.direction()]=], [=[]=], function() return object.direction() end }, -- 1230
  { [=[object.level()]=], [=[]=], function() return object.level() end }, -- 1231
  { [=[object.uniqueId()]=], [=[]=], function() return object.uniqueId() end }, -- 1232
  { [=[object.spaces()]=], [=[]=], function() return object.spaces() end }, -- 1233
  { [=[object.boundBox()[3] - object.boundBox()[1]]=], [=[]=], function() return object.boundBox()[3] - object.boundBox()[1] end }, -- 1234
  { [=[object.toAbsolutePosition({ 1, 2 })[1] - object.position()[1]]=], [=[]=], function() return object.toAbsolutePosition({ 1, 2 })[1] - object.position()[1] end }, -- 1235
  { [=[object.toAbsolutePosition({ 1, 2 })[2] - object.position()[2]]=], [=[]=], function() return object.toAbsolutePosition({ 1, 2 })[2] - object.position()[2] end }, -- 1236
  { [=[object.health()]=], [=[]=], function() return object.health() end }, -- 1237
  { [=[object.inputNodeCount()]=], [=[]=], function() return object.inputNodeCount() end }, -- 1238
  { [=[object.outputNodeCount()]=], [=[]=], function() return object.outputNodeCount() end }, -- 1239
  { [=[object.getInputNodePosition(0)]=], [=[]=], function() return object.getInputNodePosition(0) end }, -- 1240
  { [=[object.getInputNodePosition(5)]=], [=[]=], function() return object.getInputNodePosition(5) end }, -- 1241
  { [=[object.getOutputNodePosition(0)]=], [=[]=], function() return object.getOutputNodePosition(0) end }, -- 1242
  { [=[object.getInputNodeLevel(0)]=], [=[]=], function() return object.getInputNodeLevel(0) end }, -- 1243
  { [=[object.getInputNodeLevel(5)]=], [=[]=], function() return object.getInputNodeLevel(5) end }, -- 1244
  { [=[object.getOutputNodeLevel(0)]=], [=[]=], function() return object.getOutputNodeLevel(0) end }, -- 1245
  { [=[object.setOutputNodeLevel(0, true)]=], [=[]=], function() return object.setOutputNodeLevel(0, true) end }, -- 1246
  { [=[object.getOutputNodeLevel(0)  #2]=], [=[]=], function() return object.getOutputNodeLevel(0) end }, -- 1247
  { [=[object.setOutputNodeLevel(5, true)]=], [=[]=], function() return object.setOutputNodeLevel(5, true) end }, -- 1248
  { [=[object.setAllOutputNodes(false)]=], [=[]=], function() return object.setAllOutputNodes(false) end }, -- 1249
  { [=[object.getOutputNodeLevel(0)  #3]=], [=[]=], function() return object.getOutputNodeLevel(0) end }, -- 1250
  { [=[object.isInputNodeConnected(0)]=], [=[]=], function() return object.isInputNodeConnected(0) end }, -- 1251
  { [=[object.isInputNodeConnected(5)]=], [=[]=], function() return object.isInputNodeConnected(5) end }, -- 1252
  { [=[object.isOutputNodeConnected(0)]=], [=[]=], function() return object.isOutputNodeConnected(0) end }, -- 1253
  { [=[object.getInputNodeIds(0)]=], [=[]=], function() return object.getInputNodeIds(0) end }, -- 1254
  { [=[object.getOutputNodeIds(0)]=], [=[]=], function() return object.getOutputNodeIds(0) end }, -- 1255
  { [=[object.getOutputNodeIds(5)]=], [=[]=], function() return object.getOutputNodeIds(5) end }, -- 1256
  { [=[object.setInteractive(true)]=], [=[]=], function() return object.setInteractive(true) end }, -- 1257
  { [=[object.setLightColor({ 1, 2, 3 })]=], [=[]=], function() return object.setLightColor({ 1, 2, 3 }) end }, -- 1258
  { [=[object.getLightColor()]=], [=[]=], function() return object.getLightColor() end }, -- 1259
  { [=[object.setLightColor("red")]=], [=[]=], function() return object.setLightColor("red") end }, -- 1260
  { [=[object.getLightColor()  #2]=], [=[]=], function() return object.getLightColor() end }, -- 1261
  { [=[object.setLightColor({ 1, 2, 3, 4 })]=], [=[]=], function() return object.setLightColor({ 1, 2, 3, 4 }) end }, -- 1262
  { [=[object.getLightColor()  #3]=], [=[]=], function() return object.getLightColor() end }, -- 1263
  { [=[object.setProcessingDirectives("?a")]=], [=[]=], function() return object.setProcessingDirectives("?a") end }, -- 1264
  { [=[object.setSoundEffectEnabled(true)]=], [=[]=], function() return object.setSoundEffectEnabled(true) end }, -- 1265
  { [=[object.say("hello")]=], [=[]=], function() return object.say("hello") end }, -- 1266
  { [=[object.say("hello <a>", { a = "b" })]=], [=[]=], function() return object.say("hello <a>", { a = "b" }) end }, -- 1267
  { [=[object.say("hello", nil, { fontSize = 5 })]=], [=[]=], function() return object.say("hello", nil, { fontSize = 5 }) end }, -- 1268
  { [=[object.say("")]=], [=[]=], function() return object.say("") end }, -- 1269
  { [=[object.sayPortrait("hello", "/x.png")]=], [=[]=], function() return object.sayPortrait("hello", "/x.png") end }, -- 1270
  { [=[object.isTouching(entity.id())]=], [=[]=], function() return object.isTouching(entity.id()) end }, -- 1271
  { [=[object.isTouching(987654)]=], [=[]=], function() return object.isTouching(987654) end }, -- 1272
  { [=[object.setConfigParameter("probe.added", 5)]=], [=[]=], function() return object.setConfigParameter("probe.added", 5) end }, -- 1273
  { [=[config.getParameter("probe.added")]=], [=[]=], function() return config.getParameter("probe.added") end }, -- 1274
  { [=[object.setConfigParameter("added", { 1, 2 })]=], [=[]=], function() return object.setConfigParameter("added", { 1, 2 }) end }, -- 1275
  { [=[config.getParameter("added")]=], [=[]=], function() return config.getParameter("added") end }, -- 1276
  { [=[object.setConfigParameter("added", nil)]=], [=[]=], function() return object.setConfigParameter("added", nil) end }, -- 1277
  { [=[config.getParameter("added", "gone")]=], [=[]=], function() return config.getParameter("added", "gone") end }, -- 1278
  { [=[object.setAnimationParameter("a", 1)]=], [=[]=], function() return object.setAnimationParameter("a", 1) end }, -- 1279
  { [=[object.setOfferedQuests({ "bootship" })]=], [=[]=], function() return object.setOfferedQuests({ "bootship" }) end }, -- 1280
  { [=[object.setOfferedQuests()]=], [=[]=], function() return object.setOfferedQuests() end }, -- 1281
  { [=[object.setTurnInQuests({ "bootship" })]=], [=[]=], function() return object.setTurnInQuests({ "bootship" }) end }, -- 1282
  { [=[object.setTurnInQuests()]=], [=[]=], function() return object.setTurnInQuests() end }, -- 1283
  { [=[object.setDamageSources()]=], [=[]=], function() return object.setDamageSources() end }, -- 1284
  { [=[object.setDamageSources({ { poly = { { 0, 0 }, { 1, 0 }, { 1, 1 } }, damage = 5 } })]=], [=[]=], function() return object.setDamageSources({ { poly = { { 0, 0 }, { 1, 0 }, { 1, 1 } }, damage = 5 } }) end }, -- 1285
  { [=[object.setMaterialSpaces({ { { 0, 0 }, "metamaterial:door" } })]=], [=[]=], function() return object.setMaterialSpaces({ { { 0, 0 }, "metamaterial:door" } }) end }, -- 1286
  { [=[object.setMaterialSpaces({ { { 0, 0 }, "nothing" } })]=], [=[]=], function() return object.setMaterialSpaces({ { { 0, 0 }, "nothing" } }) end }, -- 1287
  { [=[object.setMaterialSpaces()]=], [=[]=], function() return object.setMaterialSpaces() end }, -- 1288
  { [=[physics.setCollisionEnabled("a", true)]=], [=[]=], function() return physics.setCollisionEnabled("a", true) end }, -- 1289
  { [=[storage.x]=], [=[]=], function() return storage.x end }, -- 1290
  { [=[(function() storage.x = { 1, 2 } return storage.x end)()]=], [=[]=], function() return (function() storage.x = { 1, 2 } return storage.x end)() end }, -- 1291
}
probeCases.monster = {
  { [=[monster.type()]=], [=[]=], function() return monster.type() end }, -- 1294
  { [=[monster.seed()]=], [=[]=], function() return monster.seed() end }, -- 1295
  { [=[monster.level()]=], [=[]=], function() return monster.level() end }, -- 1296
  { [=[monster.uniqueParameters()]=], [=[]=], function() return monster.uniqueParameters() end }, -- 1297
  { [=[(function() local p = monster.toAbsolutePosition({ 1, 2 }) return p[1] - mcontroller.xPosition(), p[2] - mcontroller.yPosition() end)()]=], [=[]=], function() return (function() local p = monster.toAbsolutePosition({ 1, 2 }) return p[1] - mcontroller.xPosition(), p[2] - mcontroller.yPosition() end)() end }, -- 1298
  { [=[(function() local p = monster.mouthPosition() return p[1] - mcontroller.xPosition(), p[2] - mcontroller.yPosition() end)()]=], [=[]=], function() return (function() local p = monster.mouthPosition() return p[1] - mcontroller.xPosition(), p[2] - mcontroller.yPosition() end)() end }, -- 1299
  { [=[monster.setDamageOnTouch(true)]=], [=[]=], function() return monster.setDamageOnTouch(true) end }, -- 1300
  { [=[monster.setDamageParts({ "body" })]=], [=[]=], function() return monster.setDamageParts({ "body" }) end }, -- 1301
  { [=[monster.setDamageParts({})]=], [=[]=], function() return monster.setDamageParts({}) end }, -- 1302
  { [=[monster.setDamageSources()]=], [=[]=], function() return monster.setDamageSources() end }, -- 1303
  { [=[monster.setAggressive(true)]=], [=[]=], function() return monster.setAggressive(true) end }, -- 1304
  { [=[world.entityAggressive(entity.id())]=], [=[]=], function() return world.entityAggressive(entity.id()) end }, -- 1305
  { [=[monster.setActiveSkillName("x")]=], [=[]=], function() return monster.setActiveSkillName("x") end }, -- 1306
  { [=[monster.setDropPool("money")]=], [=[]=], function() return monster.setDropPool("money") end }, -- 1307
  { [=[monster.setDropPool({ default = "money" })]=], [=[]=], function() return monster.setDropPool({ default = "money" }) end }, -- 1308
  { [=[monster.setDropPool(5)]=], [=[]=], function() return monster.setDropPool(5) end }, -- 1309
  { [=[monster.setDeathParticleBurst("dust")]=], [=[]=], function() return monster.setDeathParticleBurst("dust") end }, -- 1310
  { [=[monster.setDeathSound("hum")]=], [=[]=], function() return monster.setDeathSound("hum") end }, -- 1311
  { [=[monster.setPhysicsForces({})]=], [=[]=], function() return monster.setPhysicsForces({}) end }, -- 1312
  { [=[monster.setName("Renamed")]=], [=[]=], function() return monster.setName("Renamed") end }, -- 1313
  { [=[world.entityName(entity.id())]=], [=[]=], function() return world.entityName(entity.id()) end }, -- 1314
  { [=[monster.setDisplayNametag(true)]=], [=[]=], function() return monster.setDisplayNametag(true) end }, -- 1315
  { [=[monster.say("hello <a>", { a = "b" })]=], [=[]=], function() return monster.say("hello <a>", { a = "b" }) end }, -- 1316
  { [=[monster.sayPortrait("hello", "/x.png")]=], [=[]=], function() return monster.sayPortrait("hello", "/x.png") end }, -- 1317
  { [=[monster.setDamageTeam({ type = "enemy", team = 5 })]=], [=[]=], function() return monster.setDamageTeam({ type = "enemy", team = 5 }) end }, -- 1318
  { [=[entity.damageTeam()]=], [=[]=], function() return entity.damageTeam() end }, -- 1319
  { [=[monster.setDamageTeam({ type = "nothing" })]=], [=[]=], function() return monster.setDamageTeam({ type = "nothing" }) end }, -- 1320
  { [=[monster.setDamageTeam(3)]=], [=[]=], function() return monster.setDamageTeam(3) end }, -- 1321
  { [=[monster.setDamageBar("Special")]=], [=[]=], function() return monster.setDamageBar("Special") end }, -- 1322
  { [=[monster.setDamageBar("nothing")]=], [=[]=], function() return monster.setDamageBar("nothing") end }, -- 1323
  { [=[monster.setInteractive(true)]=], [=[]=], function() return monster.setInteractive(true) end }, -- 1324
  { [=[monster.setAnimationParameter("a", { 1 })]=], [=[]=], function() return monster.setAnimationParameter("a", { 1 }) end }, -- 1325
  { [=[monster.flyTo({ 1, 2 })]=], [=[]=], function() return monster.flyTo({ 1, 2 }) end }, -- 1326
}
probeCases.npc = {
  { [=[npc.species()]=], [=[]=], function() return npc.species() end }, -- 1329
  { [=[npc.gender()]=], [=[]=], function() return npc.gender() end }, -- 1330
  { [=[npc.humanoidIdentity()]=], [=[]=], function() return npc.humanoidIdentity() end }, -- 1331
  { [=[npc.npcType()]=], [=[]=], function() return npc.npcType() end }, -- 1332
  { [=[npc.seed()]=], [=[]=], function() return npc.seed() end }, -- 1333
  { [=[npc.level()]=], [=[]=], function() return npc.level() end }, -- 1334
  { [=[npc.dropPools()]=], [=[]=], function() return npc.dropPools() end }, -- 1335
  { [=[npc.setDropPools({ "money" })]=], [=[]=], function() return npc.setDropPools({ "money" }) end }, -- 1336
  { [=[npc.dropPools()  #2]=], [=[]=], function() return npc.dropPools() end }, -- 1337
  { [=[npc.energy()]=], [=[]=], function() return npc.energy() end }, -- 1338
  { [=[npc.maxEnergy()]=], [=[]=], function() return npc.maxEnergy() end }, -- 1339
  { [=[npc.say("hello")]=], [=[]=], function() return npc.say("hello") end }, -- 1340
  { [=[npc.say("hello <a>", { a = "b" }, { fontSize = 4 })]=], [=[]=], function() return npc.say("hello <a>", { a = "b" }, { fontSize = 4 }) end }, -- 1341
  { [=[npc.sayPortrait("hello", "/x.png")]=], [=[]=], function() return npc.sayPortrait("hello", "/x.png") end }, -- 1342
  { [=[npc.emote("happy")]=], [=[]=], function() return npc.emote("happy") end }, -- 1343
  { [=[npc.emote("nothing")]=], [=[]=], function() return npc.emote("nothing") end }, -- 1344
  { [=[npc.dance("steer")]=], [=[]=], function() return npc.dance("steer") end }, -- 1345
  { [=[npc.dance("nothing")]=], [=[]=], function() return npc.dance("nothing") end }, -- 1346
  { [=[npc.dance()]=], [=[]=], function() return npc.dance() end }, -- 1347
  { [=[npc.setInteractive(true)]=], [=[]=], function() return npc.setInteractive(true) end }, -- 1348
  { [=[npc.isLounging()]=], [=[]=], function() return npc.isLounging() end }, -- 1349
  { [=[npc.loungingIn()]=], [=[]=], function() return npc.loungingIn() end }, -- 1350
  { [=[npc.setLounging(987654)]=], [=[]=], function() return npc.setLounging(987654) end }, -- 1351
  { [=[npc.setLounging(entity.id())]=], [=[]=], function() return npc.setLounging(entity.id()) end }, -- 1352
  { [=[npc.resetLounging()]=], [=[]=], function() return npc.resetLounging() end }, -- 1353
  { [=[npc.setOfferedQuests({ "bootship" })]=], [=[]=], function() return npc.setOfferedQuests({ "bootship" }) end }, -- 1354
  { [=[npc.setOfferedQuests()]=], [=[]=], function() return npc.setOfferedQuests() end }, -- 1355
  { [=[npc.setTurnInQuests({ "bootship" })]=], [=[]=], function() return npc.setTurnInQuests({ "bootship" }) end }, -- 1356
  { [=[npc.setTurnInQuests()]=], [=[]=], function() return npc.setTurnInQuests() end }, -- 1357
  { [=[npc.getItemSlot("primary")]=], [=[]=], function() return npc.getItemSlot("primary") end }, -- 1358
  { [=[npc.getItemSlot("nothing")]=], [=[]=], function() return npc.getItemSlot("nothing") end }, -- 1359
  { [=[npc.setItemSlot("primary", { name = "commonassaultrifle", parameters = { seed = 7, level = 2 } })]=], [=[]=], function() return npc.setItemSlot("primary", { name = "commonassaultrifle", parameters = { seed = 7, level = 2 } }) end }, -- 1360
  { [=[npc.getItemSlot("primary")  #2]=], [=[]=], function() return npc.getItemSlot("primary") end }, -- 1361
  { [=[world.entityHandItem(entity.id(), "primary")]=], [=[]=], function() return world.entityHandItem(entity.id(), "primary") end }, -- 1362
  { [=[npc.setItemSlot("alt", "torch")]=], [=[]=], function() return npc.setItemSlot("alt", "torch") end }, -- 1363
  { [=[npc.getItemSlot("alt")]=], [=[]=], function() return npc.getItemSlot("alt") end }, -- 1364
  { [=[npc.setItemSlot("chest", "human1chest")]=], [=[]=], function() return npc.setItemSlot("chest", "human1chest") end }, -- 1365
  { [=[npc.setItemSlot("head", "ironbar")]=], [=[]=], function() return npc.setItemSlot("head", "ironbar") end }, -- 1366
  { [=[npc.getItemSlot("head")]=], [=[]=], function() return npc.getItemSlot("head") end }, -- 1367
  { [=[npc.setItemSlot("chest", nil)]=], [=[]=], function() return npc.setItemSlot("chest", nil) end }, -- 1368
  { [=[npc.getItemSlot("chest")]=], [=[]=], function() return npc.getItemSlot("chest") end }, -- 1369
  { [=[npc.setItemSlot("nothing", "torch")]=], [=[]=], function() return npc.setItemSlot("nothing", "torch") end }, -- 1370
  { [=[npc.setItemSlot("primary", "nothing")]=], [=[]=], function() return npc.setItemSlot("primary", "nothing") end }, -- 1371
  { [=[npc.getItemSlot("primary")  #3]=], [=[]=], function() return npc.getItemSlot("primary") end }, -- 1372
  { [=[npc.disableWornArmor(true)]=], [=[]=], function() return npc.disableWornArmor(true) end }, -- 1373
  { [=[npc.beginPrimaryFire()]=], [=[]=], function() return npc.beginPrimaryFire() end }, -- 1374
  { [=[npc.endPrimaryFire()]=], [=[]=], function() return npc.endPrimaryFire() end }, -- 1375
  { [=[npc.beginAltFire()]=], [=[]=], function() return npc.beginAltFire() end }, -- 1376
  { [=[npc.endAltFire()]=], [=[]=], function() return npc.endAltFire() end }, -- 1377
  { [=[npc.setShifting(true)]=], [=[]=], function() return npc.setShifting(true) end }, -- 1378
  { [=[npc.setDamageOnTouch(true)]=], [=[]=], function() return npc.setDamageOnTouch(true) end }, -- 1379
  { [=[npc.setAimPosition(at(5, 5))]=], [=[]=], function() return npc.setAimPosition(at(5, 5)) end }, -- 1380
  { [=[npc.aimPosition()[1] - at(5, 5)[1]]=], [=[]=], function() return npc.aimPosition()[1] - at(5, 5)[1] end }, -- 1381
  { [=[npc.setDeathParticleBurst("dust")]=], [=[]=], function() return npc.setDeathParticleBurst("dust") end }, -- 1382
  { [=[npc.setStatusText("x")]=], [=[]=], function() return npc.setStatusText("x") end }, -- 1383
  { [=[npc.setDisplayNametag(true)]=], [=[]=], function() return npc.setDisplayNametag(true) end }, -- 1384
  { [=[npc.setDamageTeam({ type = "friendly", team = 1 })]=], [=[]=], function() return npc.setDamageTeam({ type = "friendly", team = 1 }) end }, -- 1385
  { [=[entity.damageTeam()]=], [=[]=], function() return entity.damageTeam() end }, -- 1386
  { [=[npc.setAggressive(true)]=], [=[]=], function() return npc.setAggressive(true) end }, -- 1387
  { [=[world.entityAggressive(entity.id())]=], [=[]=], function() return world.entityAggressive(entity.id()) end }, -- 1388
}
probeCases.actormc = {
  { [=[mcontroller.baseParameters()]=], [=[]=], function() return mcontroller.baseParameters() end }, -- 1391
  { [=[mcontroller.walking()]=], [=[]=], function() return mcontroller.walking() end }, -- 1392
  { [=[mcontroller.running()]=], [=[]=], function() return mcontroller.running() end }, -- 1393
  { [=[mcontroller.movingDirection()]=], [=[]=], function() return mcontroller.movingDirection() end }, -- 1394
  { [=[mcontroller.facingDirection()]=], [=[]=], function() return mcontroller.facingDirection() end }, -- 1395
  { [=[mcontroller.crouching()]=], [=[]=], function() return mcontroller.crouching() end }, -- 1396
  { [=[mcontroller.flying()]=], [=[]=], function() return mcontroller.flying() end }, -- 1397
  { [=[mcontroller.falling()]=], [=[]=], function() return mcontroller.falling() end }, -- 1398
  { [=[mcontroller.canJump()]=], [=[]=], function() return mcontroller.canJump() end }, -- 1399
  { [=[mcontroller.jumping()]=], [=[]=], function() return mcontroller.jumping() end }, -- 1400
  { [=[mcontroller.groundMovement()]=], [=[]=], function() return mcontroller.groundMovement() end }, -- 1401
  { [=[mcontroller.liquidMovement()]=], [=[]=], function() return mcontroller.liquidMovement() end }, -- 1402
  { [=[mcontroller.anchorState()]=], [=[]=], function() return mcontroller.anchorState() end }, -- 1403
  { [=[mcontroller.controlRotation(0.1)]=], [=[]=], function() return mcontroller.controlRotation(0.1) end }, -- 1404
  { [=[mcontroller.controlAcceleration({ 1, 1 })]=], [=[]=], function() return mcontroller.controlAcceleration({ 1, 1 }) end }, -- 1405
  { [=[mcontroller.controlForce({ 1, 1 })]=], [=[]=], function() return mcontroller.controlForce({ 1, 1 }) end }, -- 1406
  { [=[mcontroller.controlApproachVelocity({ 1, 1 }, 5)]=], [=[]=], function() return mcontroller.controlApproachVelocity({ 1, 1 }, 5) end }, -- 1407
  { [=[mcontroller.controlApproachVelocityAlongAngle(0, 5, 5)]=], [=[]=], function() return mcontroller.controlApproachVelocityAlongAngle(0, 5, 5) end }, -- 1408
  { [=[mcontroller.controlApproachXVelocity(1, 5)]=], [=[]=], function() return mcontroller.controlApproachXVelocity(1, 5) end }, -- 1409
  { [=[mcontroller.controlApproachYVelocity(1, 5)]=], [=[]=], function() return mcontroller.controlApproachYVelocity(1, 5) end }, -- 1410
  { [=[mcontroller.controlParameters({ mass = 5 })]=], [=[]=], function() return mcontroller.controlParameters({ mass = 5 }) end }, -- 1411
  { [=[mcontroller.controlParameters({ nothing = 5 })]=], [=[]=], function() return mcontroller.controlParameters({ nothing = 5 }) end }, -- 1412
  { [=[mcontroller.controlModifiers({ speedModifier = 2 })]=], [=[]=], function() return mcontroller.controlModifiers({ speedModifier = 2 }) end }, -- 1413
  { [=[mcontroller.controlModifiers({ nothing = 5 })]=], [=[]=], function() return mcontroller.controlModifiers({ nothing = 5 }) end }, -- 1414
  { [=[mcontroller.controlMove(1, true)]=], [=[]=], function() return mcontroller.controlMove(1, true) end }, -- 1415
  { [=[mcontroller.controlMove("left")]=], [=[]=], function() return mcontroller.controlMove("left") end }, -- 1416
  { [=[mcontroller.controlMove(0)]=], [=[]=], function() return mcontroller.controlMove(0) end }, -- 1417
  { [=[mcontroller.controlFace(-1)]=], [=[]=], function() return mcontroller.controlFace(-1) end }, -- 1418
  { [=[mcontroller.controlFace(0)]=], [=[]=], function() return mcontroller.controlFace(0) end }, -- 1419
  { [=[mcontroller.controlDown()]=], [=[]=], function() return mcontroller.controlDown() end }, -- 1420
  { [=[mcontroller.controlCrouch()]=], [=[]=], function() return mcontroller.controlCrouch() end }, -- 1421
  { [=[mcontroller.controlJump(true)]=], [=[]=], function() return mcontroller.controlJump(true) end }, -- 1422
  { [=[mcontroller.controlHoldJump()]=], [=[]=], function() return mcontroller.controlHoldJump() end }, -- 1423
  { [=[mcontroller.controlFly({ 1, 0 })]=], [=[]=], function() return mcontroller.controlFly({ 1, 0 }) end }, -- 1424
  { [=[mcontroller.controlPathMove(at(5, 0))]=], [=[]=], function() return mcontroller.controlPathMove(at(5, 0)) end }, -- 1425
  { [=[mcontroller.pathfinding()]=], [=[]=], function() return mcontroller.pathfinding() end }, -- 1426
  { [=[mcontroller.autoClearControls()]=], [=[]=], function() return mcontroller.autoClearControls() end }, -- 1427
  { [=[mcontroller.clearControls()]=], [=[]=], function() return mcontroller.clearControls() end }, -- 1428
}
probeCases.projectile = {
  { [=[projectile.getParameter("speed")]=], [=[]=], function() return projectile.getParameter("speed") end }, -- 1431
  { [=[projectile.getParameter("nothing", 5)]=], [=[]=], function() return projectile.getParameter("nothing", 5) end }, -- 1432
  { [=[projectile.sourceEntity()]=], [=[~]=], function() return projectile.sourceEntity() end }, -- 1433
  { [=[projectile.powerMultiplier()]=], [=[]=], function() return projectile.powerMultiplier() end }, -- 1434
  { [=[projectile.timeToLive()]=], [=[~]=], function() return projectile.timeToLive() end }, -- 1435
  { [=[projectile.setTimeToLive(10)]=], [=[]=], function() return projectile.setTimeToLive(10) end }, -- 1436
  { [=[projectile.timeToLive()  #2]=], [=[]=], function() return projectile.timeToLive() end }, -- 1437
  { [=[projectile.collision()]=], [=[]=], function() return projectile.collision() end }, -- 1438
  { [=[projectile.power()]=], [=[]=], function() return projectile.power() end }, -- 1439
  { [=[projectile.setPower(7.5)]=], [=[]=], function() return projectile.setPower(7.5) end }, -- 1440
  { [=[projectile.power()  #2]=], [=[]=], function() return projectile.power() end }, -- 1441
  { [=[projectile.setReferenceVelocity({ 1, 2 })]=], [=[]=], function() return projectile.setReferenceVelocity({ 1, 2 }) end }, -- 1442
  { [=[projectile.setReferenceVelocity()]=], [=[]=], function() return projectile.setReferenceVelocity() end }, -- 1443
  { [=[projectile.processAction({ action = "sound", options = { "/sfx/gun/ar1.ogg" } })]=], [=[]=], function() return projectile.processAction({ action = "sound", options = { "/sfx/gun/ar1.ogg" } }) end }, -- 1444
  { [=[projectile.processAction({ action = "nothing" })]=], [=[]=], function() return projectile.processAction({ action = "nothing" }) end }, -- 1445
  { [=[projectile.processAction("x")]=], [=[]=], function() return projectile.processAction("x") end }, -- 1446
}
probeCases.vehicle = {
  { [=[vehicle.controlHeld("seat", "jump")]=], [=[]=], function() return vehicle.controlHeld("seat", "jump") end }, -- 1449
  { [=[vehicle.controlHeld("seat", "nothing")]=], [=[]=], function() return vehicle.controlHeld("seat", "nothing") end }, -- 1450
  { [=[vehicle.controlHeld("nothing", "jump")]=], [=[]=], function() return vehicle.controlHeld("nothing", "jump") end }, -- 1451
  { [=[vehicle.aimPosition("seat")]=], [=[]=], function() return vehicle.aimPosition("seat") end }, -- 1452
  { [=[vehicle.aimPosition("nothing")]=], [=[]=], function() return vehicle.aimPosition("nothing") end }, -- 1453
  { [=[vehicle.entityLoungingIn("seat")]=], [=[]=], function() return vehicle.entityLoungingIn("seat") end }, -- 1454
  { [=[vehicle.entityLoungingIn("nothing")]=], [=[]=], function() return vehicle.entityLoungingIn("nothing") end }, -- 1455
  { [=[vehicle.setLoungeEnabled("seat", true)]=], [=[]=], function() return vehicle.setLoungeEnabled("seat", true) end }, -- 1456
  { [=[vehicle.setLoungeEnabled("nothing", true)]=], [=[]=], function() return vehicle.setLoungeEnabled("nothing", true) end }, -- 1457
  { [=[vehicle.setLoungeOrientation("seat", "stand")]=], [=[]=], function() return vehicle.setLoungeOrientation("seat", "stand") end }, -- 1458
  { [=[vehicle.setLoungeOrientation("seat", "nothing")]=], [=[]=], function() return vehicle.setLoungeOrientation("seat", "nothing") end }, -- 1459
  { [=[vehicle.setLoungeEmote("seat", "happy")]=], [=[]=], function() return vehicle.setLoungeEmote("seat", "happy") end }, -- 1460
  { [=[vehicle.setLoungeEmote("seat")]=], [=[]=], function() return vehicle.setLoungeEmote("seat") end }, -- 1461
  { [=[vehicle.setLoungeDance("seat", "steer")]=], [=[]=], function() return vehicle.setLoungeDance("seat", "steer") end }, -- 1462
  { [=[vehicle.setLoungeDirectives("seat", "?a")]=], [=[]=], function() return vehicle.setLoungeDirectives("seat", "?a") end }, -- 1463
  { [=[vehicle.setLoungeStatusEffects("seat", { "burning" })]=], [=[]=], function() return vehicle.setLoungeStatusEffects("seat", { "burning" }) end }, -- 1464
  { [=[vehicle.setLoungeStatusEffects("seat", { { stat = "protection", amount = 5 } })]=], [=[]=], function() return vehicle.setLoungeStatusEffects("seat", { { stat = "protection", amount = 5 } }) end }, -- 1465
  { [=[vehicle.setPersistent(false)]=], [=[]=], function() return vehicle.setPersistent(false) end }, -- 1466
  { [=[vehicle.setInteractive(true)]=], [=[]=], function() return vehicle.setInteractive(true) end }, -- 1467
  { [=[vehicle.setDamageTeam({ type = "friendly", team = 1 })]=], [=[]=], function() return vehicle.setDamageTeam({ type = "friendly", team = 1 }) end }, -- 1468
  { [=[entity.damageTeam()]=], [=[]=], function() return entity.damageTeam() end }, -- 1469
  { [=[vehicle.setDamageSourceEnabled("nothing", true)]=], [=[]=], function() return vehicle.setDamageSourceEnabled("nothing", true) end }, -- 1470
  { [=[vehicle.setMovingCollisionEnabled("nothing", true)]=], [=[]=], function() return vehicle.setMovingCollisionEnabled("nothing", true) end }, -- 1471
  { [=[vehicle.setForceRegionEnabled("nothing", true)]=], [=[]=], function() return vehicle.setForceRegionEnabled("nothing", true) end }, -- 1472
  { [=[vehicle.setAnimationParameter("a", 1)]=], [=[]=], function() return vehicle.setAnimationParameter("a", 1) end }, -- 1473
}
probeCases.effect = {
  { [=[effect.duration()]=], [=[~]=], function() return effect.duration() end }, -- 1476
  { [=[effect.modifyDuration(5)]=], [=[]=], function() return effect.modifyDuration(5) end }, -- 1477
  { [=[effect.duration()  #2]=], [=[~]=], function() return effect.duration() end }, -- 1478
  { [=[effect.sourceEntity()]=], [=[~]=], function() return effect.sourceEntity() end }, -- 1479
  { [=[effect.setParentDirectives("?a")]=], [=[]=], function() return effect.setParentDirectives("?a") end }, -- 1480
  { [=[effect.setParentDirectives()]=], [=[]=], function() return effect.setParentDirectives() end }, -- 1481
  { [=[effect.getParameter("probe")]=], [=[]=], function() return effect.getParameter("probe") end }, -- 1482
  { [=[effect.getParameter("nothing", 5)]=], [=[]=], function() return effect.getParameter("nothing", 5) end }, -- 1483
  { [=[(function() ids = {} ids.group = effect.addStatModifierGroup({ { stat = "protection", amount = 11 } }) return type(ids.group) end)()]=], [=[]=], function() return (function() ids = {} ids.group = effect.addStatModifierGroup({ { stat = "protection", amount = 11 } }) return type(ids.group) end)() end }, -- 1484
  { [=[status.stat("protection")]=], [=[]=], function() return status.stat("protection") end }, -- 1485
  { [=[effect.setStatModifierGroup(ids.group, { { stat = "protection", amount = 22 } })]=], [=[]=], function() return effect.setStatModifierGroup(ids.group, { { stat = "protection", amount = 22 } }) end }, -- 1486
  { [=[status.stat("protection")  #2]=], [=[]=], function() return status.stat("protection") end }, -- 1487
  { [=[effect.removeStatModifierGroup(ids.group)]=], [=[]=], function() return effect.removeStatModifierGroup(ids.group) end }, -- 1488
  { [=[status.stat("protection")  #3]=], [=[]=], function() return status.stat("protection") end }, -- 1489
  { [=[effect.removeStatModifierGroup(999)]=], [=[]=], function() return effect.removeStatModifierGroup(999) end }, -- 1490
  { [=[effect.setStatModifierGroup(999, {})]=], [=[]=], function() return effect.setStatModifierGroup(999, {}) end }, -- 1491
  { [=[effect.addStatModifierGroup({ { stat = "x" } })]=], [=[]=], function() return effect.addStatModifierGroup({ { stat = "x" } }) end }, -- 1492
}
probeCases.activeitem = {
  { [=[activeItem.hand()]=], [=[]=], function() return activeItem.hand() end }, -- 1495
  { [=[activeItem.fireMode()]=], [=[]=], function() return activeItem.fireMode() end }, -- 1496
  { [=[activeItem.ownerTeam()]=], [=[]=], function() return activeItem.ownerTeam() end }, -- 1497
  { [=[activeItem.ownerPowerMultiplier()]=], [=[]=], function() return activeItem.ownerPowerMultiplier() end }, -- 1498
  { [=[activeItem.ownerAimPosition() ~= nil]=], [=[]=], function() return activeItem.ownerAimPosition() ~= nil end }, -- 1499
  { [=[activeItem.handPosition()]=], [=[]=], function() return activeItem.handPosition() end }, -- 1500
  { [=[activeItem.handPosition({ 1, 2 })]=], [=[]=], function() return activeItem.handPosition({ 1, 2 }) end }, -- 1501
  { [=[activeItem.aimAngleAndDirection(0, at(10, 5)) ~= nil]=], [=[]=], function() return activeItem.aimAngleAndDirection(0, at(10, 5)) ~= nil end }, -- 1502
  { [=[activeItem.aimAngle(0, at(10, 5)) ~= nil]=], [=[]=], function() return activeItem.aimAngle(0, at(10, 5)) ~= nil end }, -- 1503
  { [=[activeItem.setHoldingItem(true)]=], [=[]=], function() return activeItem.setHoldingItem(true) end }, -- 1504
  { [=[activeItem.setBackArmFrame("rotation")]=], [=[]=], function() return activeItem.setBackArmFrame("rotation") end }, -- 1505
  { [=[activeItem.setBackArmFrame()]=], [=[]=], function() return activeItem.setBackArmFrame() end }, -- 1506
  { [=[activeItem.setFrontArmFrame("rotation")]=], [=[]=], function() return activeItem.setFrontArmFrame("rotation") end }, -- 1507
  { [=[activeItem.setTwoHandedGrip(true)]=], [=[]=], function() return activeItem.setTwoHandedGrip(true) end }, -- 1508
  { [=[activeItem.setRecoil(true)]=], [=[]=], function() return activeItem.setRecoil(true) end }, -- 1509
  { [=[activeItem.setOutsideOfHand(true)]=], [=[]=], function() return activeItem.setOutsideOfHand(true) end }, -- 1510
  { [=[activeItem.setArmAngle(0.5)]=], [=[]=], function() return activeItem.setArmAngle(0.5) end }, -- 1511
  { [=[activeItem.handPosition({ 1, 2 })  #2]=], [=[]=], function() return activeItem.handPosition({ 1, 2 }) end }, -- 1512
  { [=[activeItem.setFacingDirection(-1)]=], [=[]=], function() return activeItem.setFacingDirection(-1) end }, -- 1513
  { [=[activeItem.setDamageSources()]=], [=[]=], function() return activeItem.setDamageSources() end }, -- 1514
  { [=[activeItem.setItemDamageSources({})]=], [=[]=], function() return activeItem.setItemDamageSources({}) end }, -- 1515
  { [=[activeItem.setShieldPolys()]=], [=[]=], function() return activeItem.setShieldPolys() end }, -- 1516
  { [=[activeItem.setItemShieldPolys({ { { 0, 0 }, { 1, 0 }, { 1, 1 } } })]=], [=[]=], function() return activeItem.setItemShieldPolys({ { { 0, 0 }, { 1, 0 }, { 1, 1 } } }) end }, -- 1517
  { [=[activeItem.setForceRegions()]=], [=[]=], function() return activeItem.setForceRegions() end }, -- 1518
  { [=[activeItem.setCursor("/cursors/reticle0.cursor")]=], [=[]=], function() return activeItem.setCursor("/cursors/reticle0.cursor") end }, -- 1519
  { [=[activeItem.setCursor()]=], [=[]=], function() return activeItem.setCursor() end }, -- 1520
  { [=[activeItem.setScriptedAnimationParameter("a", 1)]=], [=[]=], function() return activeItem.setScriptedAnimationParameter("a", 1) end }, -- 1521
  { [=[activeItem.setInventoryIcon("/humanoid/human/malebody.png:idle.2")]=], [=[]=], function() return activeItem.setInventoryIcon("/humanoid/human/malebody.png:idle.2") end }, -- 1522
  { [=[activeItem.setInstanceValue("probeAdded", { 1, 2 })]=], [=[]=], function() return activeItem.setInstanceValue("probeAdded", { 1, 2 }) end }, -- 1523
  { [=[config.getParameter("probeAdded")]=], [=[]=], function() return config.getParameter("probeAdded") end }, -- 1524
  { [=[activeItem.callOtherHandScript("x")]=], [=[]=], function() return activeItem.callOtherHandScript("x") end }, -- 1525
  { [=[activeItem.emote("happy")]=], [=[]=], function() return activeItem.emote("happy") end }, -- 1526
  { [=[item.name()]=], [=[]=], function() return item.name() end }, -- 1527
  { [=[item.count()]=], [=[]=], function() return item.count() end }, -- 1528
  { [=[item.maxStack()]=], [=[]=], function() return item.maxStack() end }, -- 1529
  { [=[item.setCount(5)]=], [=[]=], function() return item.setCount(5) end }, -- 1530
  { [=[item.count()  #2]=], [=[]=], function() return item.count() end }, -- 1531
  { [=[item.matches("luaprobeactive")]=], [=[]=], function() return item.matches("luaprobeactive") end }, -- 1532
  { [=[item.matches({ name = "luaprobeactive", count = 1 }, true)]=], [=[]=], function() return item.matches({ name = "luaprobeactive", count = 1 }, true) end }, -- 1533
  { [=[item.consume(0)]=], [=[]=], function() return item.consume(0) end }, -- 1534
  { [=[item.empty()]=], [=[]=], function() return item.empty() end }, -- 1535
  { [=[item.descriptor()]=], [=[]=], function() return item.descriptor() end }, -- 1536
  { [=[item.description()]=], [=[]=], function() return item.description() end }, -- 1537
  { [=[item.friendlyName()]=], [=[]=], function() return item.friendlyName() end }, -- 1538
  { [=[item.rarity()]=], [=[]=], function() return item.rarity() end }, -- 1539
  { [=[item.rarityString()]=], [=[]=], function() return item.rarityString() end }, -- 1540
  { [=[item.price()]=], [=[]=], function() return item.price() end }, -- 1541
  { [=[item.fuelAmount()]=], [=[]=], function() return item.fuelAmount() end }, -- 1542
  { [=[item.iconDrawables()]=], [=[]=], function() return item.iconDrawables() end }, -- 1543
  { [=[item.dropDrawables()]=], [=[]=], function() return item.dropDrawables() end }, -- 1544
  { [=[item.largeImage()]=], [=[]=], function() return item.largeImage() end }, -- 1545
  { [=[item.tooltipKind()]=], [=[]=], function() return item.tooltipKind() end }, -- 1546
  { [=[item.category()]=], [=[]=], function() return item.category() end }, -- 1547
  { [=[item.pickupSound()]=], [=[]=], function() return item.pickupSound() end }, -- 1548
  { [=[item.twoHanded()]=], [=[]=], function() return item.twoHanded() end }, -- 1549
  { [=[item.timeToLive()]=], [=[]=], function() return item.timeToLive() end }, -- 1550
  { [=[item.learnBlueprintsOnPickup()]=], [=[]=], function() return item.learnBlueprintsOnPickup() end }, -- 1551
  { [=[item.hasItemTag("weapon")]=], [=[]=], function() return item.hasItemTag("weapon") end }, -- 1552
  { [=[item.pickupQuestTemplates()]=], [=[]=], function() return item.pickupQuestTemplates() end }, -- 1553
}
probeCases.behavior = {
  { [=[type(behavior.behavior)]=], [=[]=], function() return type(behavior.behavior) end }, -- 1556
  { [=[behavior.behavior("nothing", {}, _ENV, nil)]=], [=[]=], function() return behavior.behavior("nothing", {}, _ENV, nil) end }, -- 1557
  { [=[behavior.behavior({ name = "probe", scripts = {}, root = { type = "action", name = "nothing", title = "x", parameters = {} } }, {}, _ENV, nil)]=], [=[]=], function() return behavior.behavior({ name = "probe", scripts = {}, root = { type = "action", name = "nothing", title = "x", parameters = {} } }, {}, _ENV, nil) end }, -- 1558
}
