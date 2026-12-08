#!/bin/bash
# Loaded only by the pinned, loopback-only Amethyst fixture.

iskra_wait_for() {
    local duration="$1"
    shift
    local deadline=$(( SECONDS + duration ))
    until "$@"; do
        [[ $SECONDS -lt $deadline ]] || return 1
        sleep 2
    done
}

iskra_wn_membership() {
    local client="$1" account="$2" expected="$3"
    "$client" --account "$account" --json groups show "$MLS_41" 2>>"$LOG_FILE" |
        jq -e --arg expected "$expected" '.ok == true and .result.group.self_membership == $expected' >/dev/null
}

iskra_wn_message() {
    local client="$1" account="$2" expected="$3" response
    response=$("$client" --account "$account" --json messages list "$MLS_41" --limit 40 2>>"$LOG_FILE") || return 2
    jq -e --arg expected "$expected" '
      if .ok == true and (.result.messages | type == "array") then
        any(.result.messages[]; .plaintext == $expected)
      else error("timeline unavailable") end
    ' <<<"$response" >/dev/null
}

iskra_wn_message_absent() {
    local client="$1" account="$2" marker="$3" response
    response=$("$client" --account "$account" --json messages list "$MLS_41" --limit 40 2>&1) || {
        jq -er 'select(.ok == false and .error.code == "relay_directory_failed") | "account runtime unavailable"' <<<"$response"
        return
    }
    jq -er --arg marker "$marker" '
      select(.ok == true and (.result.messages | type == "array")) |
      select(all(.result.messages[]; .plaintext != $marker)) | "marker absent from readable timeline"
    ' <<<"$response"
}

iskra_account_leaves() {
    local client="$1" account="$2" member_npub="$3" expected="$4"
    "$client" --account "$account" --json groups members "$MLS_41" 2>>"$LOG_FILE" |
        jq -e --arg member "$member_npub" --argjson expected "$expected" '
          .ok == true and (.result.members | type == "array") and
          ([.result.members[] | select(.npub == $member) | .device_count] | add // 0) == $expected
        ' >/dev/null
}

iskra_test_initial_inactivity_protection() {
    local case_id="P0 inactivity protection at first link"
    if wn_w --account "$K_NPUB" --json devices list 2>>"$LOG_FILE" |
       jq -e '.ok == true and (.result.devices | length == 2 and all(.[]; .keep_while_inactive == true))' >/dev/null; then
        record_result "$case_id" pass "both entries protected in the first roster"
    else
        record_result "$case_id" fail "inactivity protection missing from the first roster"
    fi
}

iskra_test_linked_leaves() {
    local case_id="X0 linked MLS leaves"
    if iskra_wait_for 30 iskra_account_leaves wn_w "$K_NPUB" "$K_NPUB" 3 &&
       iskra_wait_for 30 iskra_account_leaves wn_w2 "$K_NPUB" "$K_NPUB" 3; then
        record_result "$case_id" pass "both MDK clients observed three leaves for the shared npub"
    else
        record_result "$case_id" fail "the shared npub did not have three active leaves"
    fi
}

iskra_revoked_leaf_observed() {
    if iskra_account_leaves wn_w "$K_NPUB" "$K_NPUB" 2; then
        return 0
    fi
    # Amethyst is a one-shot CLI. Keep its approved removal working while
    # both surviving accounts stay active in this case.
    amy_d marmot devices sync --timeout 4 >/dev/null 2>>"$LOG_FILE"
    return 1
}

iskra_test_chat_after_device_revocation() {
    local case_id="X1 post-revocation chat" marker="iskra-fixture-post-device-revoke"
    local observation
    if ! iskra_wait_for 90 iskra_revoked_leaf_observed; then
        record_result "$case_id" fail "the remaining device never observed two active leaves in this chat"
    elif ! amy_json marmot message send "$GROUP_41" "$marker" >/dev/null; then
        record_result "$case_id" fail "publication after the device removal failed"
    elif ! iskra_wait_for 45 iskra_wn_message wn_w "$K_NPUB" "$marker" ||
         ! amy_d marmot await message "$MLS_41" --match "$marker" --timeout 45 >/dev/null 2>>"$LOG_FILE"; then
        record_result "$case_id" fail "a remaining device could not read the new epoch"
    elif ! observation=$(iskra_wn_message_absent wn_w2 "$K_NPUB" "$marker"); then
        record_result "$case_id" fail "the new message was visible on the removed device or its response could not be verified"
    else
        wn_w --account "$K_NPUB" --json devices list 2>>"$LOG_FILE" |
            jq -r '.result.devices | map(.keep_while_inactive) | "  MDK keep_while_inactive for remaining devices: \(.)"'
        record_result "$case_id" pass "three leaves became two, removed device: $observation"
    fi
}

iskra_replacement_invite_ready() {
    wn_w --account "$1" --json groups invites 2>>"$LOG_FILE" |
        jq_list invites |
        jq_group_id |
        rg -Fxq -- "$MLS_41"
}

iskra_test_replace_account_in_chat() {
    local case_id="X2 replace npub in chat" marker="iskra-fixture-post-account-rotation"
    local result replacement old_observation removed_observation
    result=$(wn_w --json create-identity 2>>"$LOG_FILE") &&
        replacement=$(jq -er '.result.npub | select(type == "string" and startswith("npub1"))' <<<"$result") ||
        { record_result "$case_id" fail "cannot register a new synthetic Nostr identity"; return; }

    if ! amy_json marmot group add "$GROUP_41" "$replacement" >/dev/null ||
       ! iskra_wait_for 60 iskra_replacement_invite_ready "$replacement" ||
       ! wn_w --account "$replacement" groups accept "$MLS_41" >>"$LOG_FILE" 2>&1 ||
       ! iskra_wait_for 30 iskra_wn_membership wn_w "$replacement" member; then
        record_result "$case_id" fail "the group admin could not enroll the new npub"
    elif ! amy_json marmot group remove "$GROUP_41" "$K_NPUB" >/dev/null ||
         ! iskra_wait_for 75 iskra_wn_membership wn_w "$K_NPUB" removed ||
         ! iskra_wait_for 30 iskra_account_leaves wn_w "$replacement" "$K_NPUB" 0; then
        record_result "$case_id" fail "the old npub did not leave the group"
    elif ! amy_json marmot message send "$GROUP_41" "$marker" >/dev/null ||
         ! iskra_wait_for 45 iskra_wn_message wn_w "$replacement" "$marker"; then
        record_result "$case_id" fail "the new npub could not read after the old one was removed"
    elif ! old_observation=$(iskra_wn_message_absent wn_w "$K_NPUB" "$marker") ||
         ! removed_observation=$(iskra_wn_message_absent wn_w2 "$K_NPUB" "$marker"); then
        record_result "$case_id" fail "the new message was visible on the old identity or its response could not be verified"
    else
        record_result "$case_id" pass "old account: $old_observation, removed device: $removed_observation"
    fi
}
