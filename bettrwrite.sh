#!/bin/bash

# Script assumes it's located in ~/.config/bettrwrite/bettrwrite.sh
SCRIPT_DIR="$( cd "$( dirname "${BASH_SOURCE[0]}" )" &> /dev/null && pwd )"
CONFIG_FILE="$SCRIPT_DIR/config.json"
LOG_FILE="$HOME/bettrwrite_errors.log"
SHORTCUT_ID="$1" # Get the identifier passed by xbindkeys

# --- Configuration Loading ---
if [ ! -f "$CONFIG_FILE" ]; then
    echo "Error: Configuration file not found at $CONFIG_FILE" >> "$LOG_FILE"
    notify-send "bettrWrite Error" "Config file not found." --icon=dialog-error
    exit 1
fi

# Check if jq is installed
if ! command -v jq &> /dev/null; then
    echo "Error: jq is not installed. Please install it." >> "$LOG_FILE"
    notify-send "bettrWrite Error" "jq is required but not installed." --icon=dialog-error
    exit 1
fi

# Find the shortcut configuration using jq
shortcut_config=$(jq -r --arg id "$SHORTCUT_ID" '.shortcuts[] | select(.id == $id)' "$CONFIG_FILE")

if [ -z "$shortcut_config" ]; then
    echo "Error: Shortcut configuration for ID '$SHORTCUT_ID' not found in $CONFIG_FILE" >> "$LOG_FILE"
    notify-send "bettrWrite Error" "Shortcut '$SHORTCUT_ID' not configured." --icon=dialog-error
    exit 1
fi

# Extract details from the shortcut config
backend=$(echo "$shortcut_config" | jq -r '.backend')
model=$(echo "$shortcut_config" | jq -r '.model')
system_prompt=$(echo "$shortcut_config" | jq -r '.prompt')
ollama_options=$(echo "$shortcut_config" | jq -r '.ollama_options // {}')
openai_options=$(echo "$shortcut_config" | jq -r '.openai_options // {}')
deepseek_options=$(echo "$shortcut_config" | jq -r '.deepseek_options // {}')

# Extract global settings
ollama_base_url=$(jq -r '.settings.ollama_base_url // "http://localhost:11434"' "$CONFIG_FILE")
openai_api_key_from_config=$(jq -r '.settings.openai_api_key // ""' "$CONFIG_FILE")
deepseek_base_url=$(jq -r '.settings.deepseek_base_url // "https://api.deepseek.com"' "$CONFIG_FILE")
deepseek_api_key_from_config=$(jq -r '.settings.deepseek_api_key // ""' "$CONFIG_FILE")

# --- Helper Functions ---
log_error() {
    echo "[$(date '+%Y-%m-%d %H:%M:%S')] [$SHORTCUT_ID] $1" >> "$LOG_FILE"
}

# Show a notification, replacing this run's previous one where notify-send supports it
notification_id=""
show_notification() {
    local new_id
    if new_id=$(notify-send -p ${notification_id:+-r "$notification_id"} "$1" "$2" --icon="$3" 2>/dev/null); then
        notification_id="$new_id"
    else
        notify-send "$1" "$2" --icon="$3"
    fi
}

notify() {
    show_notification "bettrWrite ($SHORTCUT_ID)" "$1" dialog-information
}

notify_error() {
    log_error "$1"
    show_notification "bettrWrite Error ($SHORTCUT_ID)" "$1" dialog-error
}

read_selection() {
    xclip -o -selection primary 2>/dev/null
}

active_window() {
    xdotool getactivewindow 2>/dev/null
}

# Save the clipboard to $saved_clipboard. xclip can only offer one format at a time,
# so keep the most useful one: copied files, then an image, then plain text.
clipboard_type=""
save_clipboard() {
    local available type
    available=$(timeout 2 xclip -o -selection clipboard -t TARGETS 2>/dev/null)
    for type in x-special/gnome-copied-files image/png UTF8_STRING; do
        if grep -qxF "$type" <<< "$available"; then
            timeout 5 xclip -o -selection clipboard -t "$type" > "$saved_clipboard" 2>/dev/null && clipboard_type="$type"
            return
        fi
    done
}

# Put the saved clipboard back, unless something new was copied in the meantime
restore_clipboard() {
    [ -n "$clipboard_type" ] || return
    [ "$(timeout 2 xclip -o -selection clipboard 2>/dev/null; printf x)" == "${corrected_text}x" ] || return
    xclip -selection clipboard -t "$clipboard_type" -i "$saved_clipboard" > /dev/null 2>&1
}

# --- Main Logic ---

# Get selected text
# The extra "x" stops $(...) from dropping trailing newlines
target_window=$(active_window)
raw_selection=$(read_selection; printf x)
raw_selection="${raw_selection%x}"

# Send the text without its surrounding whitespace, which is added back afterwards
leading_space="${raw_selection%%[![:space:]]*}"
selected_text="${raw_selection#"$leading_space"}"
trailing_space="${selected_text##*[![:space:]]}"
selected_text="${selected_text%"$trailing_space"}"

# Check if text was selected
if [ -z "$selected_text" ]; then
    notify "No text selected"
    exit 1
fi

notify "Working on it..."

# The API calls below pass text through jq --arg, which does the JSON escaping

corrected_text=""
error_message=""

# --- Backend API Calls ---
if [ "$backend" == "openai" ]; then
    # --- OpenAI Logic ---
    API_KEY="${OPENAI_API_KEY:-$openai_api_key_from_config}"
    if [ -z "$API_KEY" ] || [ "$API_KEY" == "YOUR_OPENAI_API_KEY_OR_NULL" ]; then
        notify_error "OpenAI API key not configured."
        exit 1
    fi

    # Prepare JSON payload
    # Combine system prompt and user text in messages array
    # Merge options from config
    payload=$(jq -n --arg sys_prompt "$system_prompt" --arg user_text "$selected_text" --arg model "$model" --argjson options "$openai_options" \
     '{ model: $model, messages: [ {role: "system", content: $sys_prompt}, {role: "user", content: $user_text} ] } + $options' )

    response=$(curl -s https://api.openai.com/v1/chat/completions \
      -H "Content-Type: application/json" \
      -H "Authorization: Bearer $API_KEY" \
      -d "$payload")

    # Check for API errors
     if echo "$response" | jq -e '.error' > /dev/null; then
        error_message=$(echo "$response" | jq -r '.error.message // "Unknown OpenAI error"')
    else
        # Extract corrected text
        corrected_text=$(echo "$response" | jq -r '.choices[0].message.content // empty')
         if [ -z "$corrected_text" ]; then
             error_message="Failed to extract corrected text from OpenAI response."
             log_error "OpenAI Response: $response"
         fi
    fi

elif [ "$backend" == "deepseek" ]; then
    # --- DeepSeek Logic (OpenAI-compatible API) ---
    # The key saved in the config wins; the environment variable is the fallback.
    API_KEY="${deepseek_api_key_from_config:-$DEEPSEEK_API_KEY}"
    if [ -z "$API_KEY" ]; then
        notify_error "DeepSeek API key not configured."
        exit 1
    fi

    payload=$(jq -n --arg sys_prompt "$system_prompt" --arg user_text "$selected_text" --arg model "$model" --argjson options "$deepseek_options" \
     '{ model: $model, messages: [ {role: "system", content: $sys_prompt}, {role: "user", content: $user_text} ] } + $options' )

    response=$(curl -sS --max-time 60 "$deepseek_base_url/chat/completions" \
      -H "Content-Type: application/json" \
      -H "Authorization: Bearer $API_KEY" \
      -d "$payload" 2>&1)

    # Check for API errors
    if echo "$response" | jq -e '.error' > /dev/null 2>&1; then
        error_message=$(echo "$response" | jq -r '.error.message // "Unknown DeepSeek error"')
    else
        # Extract corrected text
        corrected_text=$(echo "$response" | jq -r '.choices[0].message.content // empty' 2>/dev/null)
        if [ -z "$corrected_text" ]; then
            error_message="Failed to get text from DeepSeek. See $LOG_FILE."
            log_error "DeepSeek Response: $response"
        fi
    fi

elif [ "$backend" == "ollama" ]; then
    # --- Ollama Logic ---
    ollama_api_url="$ollama_base_url/api/generate"

    # Prepare JSON payload (embedding system prompt within the user prompt for /api/generate)
    full_prompt="${system_prompt}"$'\n\nText to process:\n'"${selected_text}"

    payload=$(jq -n --arg model "$model" --arg prompt "$full_prompt" --argjson options "$ollama_options" \
     '{ model: $model, prompt: $prompt, options: $options, stream: false }' )

    response=$(curl -s "$ollama_api_url" -d "$payload")

    # Check for API errors (Ollama might return 200 OK with an error field)
    if echo "$response" | jq -e '.error' > /dev/null; then
        error_message=$(echo "$response" | jq -r '.error // "Unknown Ollama error"')
    else
        # Extract corrected text
        corrected_text=$(echo "$response" | jq -r '.response // empty')
         if [ -z "$corrected_text" ]; then
             error_message="Failed to extract text from Ollama response."
             log_error "Ollama Response: $response"
         fi
    fi

else
    error_message="Invalid backend specified: $backend"
fi

# --- Output Handling ---
if [ -n "$error_message" ]; then
    notify_error "$error_message"
    exit 1
fi

if [ -z "$corrected_text" ]; then
    notify_error "Processing failed: Received empty result."
    exit 1
fi

# Models often add or drop whitespace around their reply. Trim that, then put back
# the whitespace the selection had. Indentation inside the text is left alone.
corrected_text="${corrected_text#"${corrected_text%%[![:space:]]*}"}"
corrected_text="${corrected_text%"${corrected_text##*[![:space:]]}"}"
corrected_text="${leading_space}${corrected_text}${trailing_space}"

# If the user moved to another window or selected something else while waiting,
# pasting would overwrite the wrong text. Leave the result on the clipboard instead.
if [ "$(active_window)" != "$target_window" ] || [ "$(read_selection; printf x)" != "${raw_selection}x" ]; then
    printf '%s' "$corrected_text" | xclip -selection clipboard > /dev/null 2>&1
    notify "Window or selection changed, so nothing was replaced. The result is on your clipboard."
    exit 0
fi

# Paste through the clipboard, then restore what the user had copied
saved_clipboard=$(mktemp) || { notify_error "Could not create a temporary file."; exit 1; }
trap 'rm -f "$saved_clipboard"' EXIT
save_clipboard
printf '%s' "$corrected_text" | xclip -selection clipboard > /dev/null 2>&1

# Pasting replaces the selection, so there is no need to delete it first
sleep 0.1
xdotool key ctrl+v

# Apps read the clipboard shortly after the key press, so wait before restoring it
sleep 1
restore_clipboard

notify "Text processed and replaced"

exit 0
