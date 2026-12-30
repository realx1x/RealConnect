# 由内置 ADB 以非交互方式执行。仅通过退出码报告结果。
exec 2>/dev/null
if [ "$phase" = submit ]; then
    IFS= read -r password || exit 1
fi
exec </dev/null

check_lock() {
    policy=$(dumpsys window policy) || return 1
    echo "$policy" | grep -qE "^[[:space:]]*(mCurrentUserId|userId)=$user_id$" || return 1
    # 任一阶段锁屏已消失（包括输完 PIN 后自动确认），立即成功退出，不再发送按键。
    echo "$policy" | grep -qE '^[[:space:]]*(mIsShowing|showing)=false$' && exit 0
    echo "$policy" | grep -qE '^[[:space:]]*(mIsShowing|showing)=true$' || return 1
    echo "$policy" | grep -qE '^[[:space:]]*(mSimSecure|simSecure)=false$' || return 1
    # 部分系统把遮挡状态与其他字段放在同一行。
    echo "$policy" | grep -qE '(^|[[:space:]])(mKeyguard)?[oO]ccluded=false([[:space:]]|$)' || return 1
    return 0
}

if [ "$phase" = state ]; then
    policy=$(dumpsys window policy) || exit 1
    echo "$policy" | grep -qE "^[[:space:]]*(mCurrentUserId|userId)=$user_id$" || exit 1
    echo "$policy" | grep -qE '^[[:space:]]*(mIsShowing|showing)=false$' && exit 0
    echo "$policy" | grep -qE '^[[:space:]]*(mIsShowing|showing)=true$' || exit 1
    echo "$policy" | grep -qE '^[[:space:]]*(mSimSecure|simSecure)=false$' || exit 1
    echo "$policy" | grep -qE '(^|[[:space:]])(mKeyguard)?[oO]ccluded=false([[:space:]]|$)' || exit 1
    exit 10
fi

check_focus() {
    # 只向主屏幕上有焦点的系统锁屏窗口输入，避免误发给独立窗口或其他应用。
    dumpsys window displays | sed -n '/Display: mDisplayId=0/,/mCurrentFocus=/{ /mCurrentFocus=/p; }' |
        grep -qE 'mCurrentFocus=Window\{[^ ]+ u[0-9]+ (NotificationShade|StatusBar|Keyguard)\}$' || return 1
}

primary='mBouncerShowing|mPrimaryBouncerShowing|mPrimaryBouncerFullyShown|primaryBouncerIsShowing\(\)|isPrimaryBouncerShowing\(\)'
alternate='mShowingUdfpsBouncer|mUdfpsBouncerShowing|mAlternateBouncerShowing|isAlternateBouncerShowing\(\)|isShowingAlternateBouncer\(\)'
generic='isBouncerShowing\(\)'

ui_flag() {
    printf '%s\n' "$ui" | grep -qE "(^|[[:space:]])($1)[:=][[:space:]]*$2([[:space:]]|$)"
}

read_panel() {
    ui=$(dumpsys activity service com.android.systemui/.SystemUIService |
        grep -E "(^|[[:space:]])($primary|$alternate|$generic|mRemoteInputActive|mBiometricPromptShowing)[:=]")
    # 快捷回复或应用的生物验证弹窗出现时，不上滑也不输入。
    ui_flag mRemoteInputActive false || return 1
    ui_flag 'mRemoteInputActive|mBiometricPromptShowing' true && return 1
    check_lock && check_focus
}

password_panel() {
    # isBouncerShowing() 也包含指纹等备用验证界面，单凭它不能提交密码。
    ui_flag "$alternate" true && return 1
    ui_flag "$primary" false && return 1
    ui_flag "$primary" true || { ui_flag "$generic" true && ui_flag "$alternate" false; }
}

swipe_up() {
    display_size=$(wm size -d 0 2>/dev/null |
        sed -n 's/^[^0-9]*\([0-9][0-9]*\)x\([0-9][0-9]*\).*$/\1 \2/p' | tail -n 1)
    set -- $display_size
    [ "$#" -eq 2 ] || exit 1
    width=$1
    height=$2
    case "$width:$height" in *[!0-9:]* | :* | *:) exit 1 ;; esac
    [ "${#width}" -le 5 ] && [ "${#height}" -le 5 ] || exit 1
    [ "$width" -ge 300 ] && [ "$height" -ge 300 ] || exit 1
    # 从锁屏下方偏左上滑，避开中间的屏下指纹区域和底部快捷按钮。
    input -d 0 swipe "$((width / 3))" "$((height * 7 / 8))" \
        "$((width / 3))" "$((height / 3))" 320 >/dev/null
}

if [ "$phase" = prepare ]; then
    check_lock || exit 1
    # 复现手动亮屏后上滑的路径，避免请求系统解锁时先弹出指纹验证。
    input -d 0 keyevent KEYCODE_WAKEUP >/dev/null || exit 1
    swiped=false
    sleep 0.3
    for wait in 1 2 3 4 5 6 7 8 9 10 11 12; do
        sleep 0.25
        check_lock || continue
        echo "$policy" | grep -qE 'screenState=SCREEN_STATE_(OFF|TURNING_)|mScreenOnFully=false' && continue
        echo "$policy" | grep -qE 'interactiveState=INTERACTIVE_STATE_(SLEEP|WAKING|GOING_TO_SLEEP)' && continue
        read_panel || continue
        password_panel && exit 10
        if [ "$swiped" = false ]; then
            swipe_up || exit 1
            swiped=true
        fi
    done
    [ "$swiped" = true ] && exit 11
    exit 1
fi

# 仅在首个字符输入之前返回 12，供主程序区分界面变化与提交后失败。
[ "$phase" = submit ] && read_panel && password_panel || exit 12
# 每次只传递一个字符，避免整段密码出现在进程参数中，也保留字面量 %s。
while [ -n "$password" ]; do
    rest=${password#?}
    input -d 0 text "${password%"$rest"}" >/dev/null || exit 1
    password=$rest
    if [ -n "$password" ]; then
        check_lock || exit 1
        check_focus || exit 1
    fi
done
# 部分手机输入完整 PIN 后会自行确认。
sleep 0.4
check_lock || exit 1
if read_panel && password_panel; then
    input -d 0 keyevent KEYCODE_ENTER >/dev/null || exit 1
fi
for wait in 1 2 3 4 5; do
    sleep 0.25
    check_lock || exit 1
done
exit 1
