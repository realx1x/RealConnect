package com.realconnect.ai;

import android.app.UiAutomation;
import android.os.Bundle;
import android.os.HandlerThread;
import android.os.Looper;
import android.util.Base64;
import android.view.accessibility.AccessibilityNodeInfo;
import java.nio.charset.StandardCharsets;

// 随 ADB 单次执行。只向当前前台应用的空白普通输入框写入文字，不按回车。
// 更新内置 JAR 时使用 JDK 17、Android 35 的 android.jar 和 D8 8.8.34 编译。
// javac --release 8 -encoding UTF-8 -g:none -cp android.jar -d . FocusedInput.java
// java -cp r8.jar com.android.tools.r8.D8 --release --min-api 26 --lib android.jar --output FocusedInput.jar com/realconnect/ai/FocusedInput.class
public final class FocusedInput {
    private static String write(UiAutomation ui, String pkg, String text) {
        AccessibilityNodeInfo root = ui.getRootInActiveWindow();
        if (root == null) return "RC_INPUT_NO_FIELD";
        if (!pkg.equals(String.valueOf(root.getPackageName()))) return "RC_INPUT_BLOCKED";
        AccessibilityNodeInfo field = root.findFocus(AccessibilityNodeInfo.FOCUS_INPUT);
        if (field == null || !field.refresh()) return "RC_INPUT_NO_FIELD";
        int type = field.getInputType() & 0xfff;
        if (field.isPassword() || !pkg.equals(String.valueOf(field.getPackageName()))
                || type == 0x81 || type == 0x91 || type == 0xe1 || type == 0x12) {
            return "RC_INPUT_BLOCKED";
        }
        if (!field.isFocused() || !field.isEditable() || !field.isEnabled()
                || !field.isVisibleToUser() || (type & 15) < 1 || (type & 15) > 4) return "RC_INPUT_NO_FIELD";
        CharSequence before = field.getText();
        if (before != null && before.length() != 0 && !field.isShowingHintText()
                && !before.toString().equals(String.valueOf(field.getHintText()))) return "RC_INPUT_CONTENT";
        Bundle args = new Bundle();
        args.putCharSequence(AccessibilityNodeInfo.ACTION_ARGUMENT_SET_TEXT_CHARSEQUENCE, text);
        return field.performAction(AccessibilityNodeInfo.ACTION_SET_TEXT, args)
                ? "RC_INPUT_OK" : "RC_INPUT_REFUSED";
    }

    // app_process 没有应用的 ActivityThread。只在系统未初始化主消息循环时补齐。
    @SuppressWarnings("deprecation")
    private static void prepareLooper() {
        if (Looper.getMainLooper() == null && Looper.myLooper() == null) {
            Looper.prepareMainLooper();
        }
    }

    public static void main(String[] args) {
        String result = "RC_INPUT_MANUAL";
        HandlerThread thread = new HandlerThread("RealConnectInput");
        try {
            prepareLooper();
            thread.start();
            // 与 Android 自带的 uiautomator 一样，连接仅在本次 shell 进程中有效。
            Object connection = Class.forName("android.app.UiAutomationConnection")
                    .getConstructor().newInstance();
            UiAutomation ui = UiAutomation.class
                    .getConstructor(Looper.class, Class.forName("android.app.IUiAutomationConnection"))
                    .newInstance(thread.getLooper(), connection);
            UiAutomation.class.getMethod("connect", int.class)
                    .invoke(ui, UiAutomation.FLAG_DONT_SUPPRESS_ACCESSIBILITY_SERVICES);
            try {
                String text = new String(Base64.decode(args[1], Base64.DEFAULT), StandardCharsets.UTF_8);
                result = write(ui, args[0], text);
            } finally {
                UiAutomation.class.getMethod("disconnect").invoke(ui);
            }
        } catch (Exception | LinkageError unavailable) {
            // 部分系统不提供 shell 自动化接口。禁止输出异常中的页面内容。
        } finally {
            thread.quitSafely();
        }
        System.out.println(result);
        System.exit(0);
    }
}
