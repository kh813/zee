-- Standard Text Tools & Markdown Outline Provider (Lua 5.4)
local M = {}

local function split_lines(text)
    local lines = {}
    if text == "" then
        return lines
    end
    local pos = 1
    local len = #text
    while pos <= len do
        local nl = string.find(text, "\n", pos, true)
        if nl then
            local line = string.sub(text, pos, nl - 1)
            if string.sub(line, -1) == "\r" then
                line = string.sub(line, 1, -2)
            end
            table.insert(lines, line)
            pos = nl + 1
        else
            local line = string.sub(text, pos, len)
            if string.sub(line, -1) == "\r" then
                line = string.sub(line, 1, -2)
            end
            table.insert(lines, line)
            break
        end
    end
    return lines
end

local function trim(s)
    return (s:gsub("^%s+", ""):gsub("%s+$", ""))
end

local function to_snake_case(s)
    local out = {}
    local prev_is_lower = false
    for i = 1, #s do
        local c = string.sub(s, i, i)
        if c:match("%u") then
            if prev_is_lower then
                table.insert(out, "_")
            end
            table.insert(out, c:lower())
            prev_is_lower = false
        elseif c == "-" or c == " " then
            table.insert(out, "_")
            prev_is_lower = false
        else
            table.insert(out, c)
            prev_is_lower = c:match("%w") ~= nil
        end
    end
    return table.concat(out)
end

local function to_camel_case(s)
    local out = {}
    local capitalize_next = false
    for i = 1, #s do
        local c = string.sub(s, i, i)
        if c == "_" or c == "-" or c == " " then
            capitalize_next = true
        elseif capitalize_next then
            table.insert(out, c:upper())
            capitalize_next = false
        elseif i == 1 then
            table.insert(out, c:lower())
        else
            table.insert(out, c)
        end
    end
    return table.concat(out)
end

local function json_escape(s)
    return (s
        :gsub("\\", "\\\\")
        :gsub('"', '\\"')
        :gsub("\b", "\\b")
        :gsub("\f", "\\f")
        :gsub("\n", "\\n")
        :gsub("\r", "\\r")
        :gsub("\t", "\\t"))
end

local function encode_node(node)
    local children_json = {}
    for _, child in ipairs(node.children) do
        table.insert(children_json, encode_node(child))
    end
    return string.format(
        '{"title":"%s","level":%d,"line":%d,"children":[%s],"is_expanded":true}',
        json_escape(node.title),
        node.level,
        node.line,
        table.concat(children_json, ",")
    )
end

function M.parse_outline(content)
    local lines = split_lines(content)
    local roots = {}
    local stack = {}
    local in_code_block = false

    for idx, line in ipairs(lines) do
        local t = trim(line)
        if t:sub(1, 3) == "```" or t:sub(1, 3) == "~~~" then
            in_code_block = not in_code_block
        elseif not in_code_block and t:sub(1, 1) == "#" then
            local hashes = t:match("^(#+)")
            local level = hashes and #hashes or 0
            if level >= 1 and level <= 6 then
                local rest = trim(t:sub(level + 1))
                if rest ~= "" then
                    local node = {
                        title = rest,
                        level = level,
                        line = idx - 1,
                        children = {},
                    }
                    while #stack > 0 and stack[#stack].level >= level do
                        local popped = table.remove(stack)
                        if #stack > 0 then
                            table.insert(stack[#stack].children, popped)
                        else
                            table.insert(roots, popped)
                        end
                    end
                    table.insert(stack, node)
                end
            end
        end
    end

    while #stack > 0 do
        local popped = table.remove(stack)
        if #stack > 0 then
            table.insert(stack[#stack].children, popped)
        else
            table.insert(roots, popped)
        end
    end

    local encoded = {}
    for _, root in ipairs(roots) do
        table.insert(encoded, encode_node(root))
    end
    return "[" .. table.concat(encoded, ",") .. "]"
end

function M.transform_text(cmd, text)
    if cmd == "format_json" then
        return zee.format_json(text)
    elseif cmd == "minify_json" then
        return zee.minify_json(text)
    elseif cmd == "sort_lines" then
        local lines = split_lines(text)
        table.sort(lines)
        return table.concat(lines, "\n")
    elseif cmd == "reverse_lines" then
        local lines = split_lines(text)
        local n = #lines
        for i = 1, math.floor(n / 2) do
            lines[i], lines[n - i + 1] = lines[n - i + 1], lines[i]
        end
        return table.concat(lines, "\n")
    elseif cmd == "to_uppercase" then
        return string.upper(text)
    elseif cmd == "to_lowercase" then
        return string.lower(text)
    elseif cmd == "to_snake_case" then
        return to_snake_case(text)
    elseif cmd == "to_camel_case" then
        return to_camel_case(text)
    end
    return text
end

function M.execute_command(cmd, args)
    return M.transform_text(cmd, args)
end

return M
