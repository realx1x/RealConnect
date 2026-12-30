package com.realconnect.ai;

import android.content.ClipData;
import android.content.ClipDescription;
import android.os.IBinder;
import android.os.PersistableBundle;
import android.util.Base64;
import java.lang.reflect.Method;
import java.nio.charset.StandardCharsets;
import java.util.Arrays;
import java.util.UUID;

// 与 FocusedInput 相同的方式单独编译为 ClipboardInput.jar，不依赖控件树或输入法。
public final class ClipboardInput {
    private static boolean put(String text, int user) throws Exception {
        Object binder = Class.forName("android.os.ServiceManager")
                .getMethod("getService", String.class).invoke(null, "clipboard");
        Object service = Class.forName("android.content.IClipboard$Stub")
                .getMethod("asInterface", IBinder.class).invoke(null, binder);
        Class<?> api = Class.forName("android.content.IClipboard");
        String label = UUID.randomUUID().toString();
        ClipData clip = ClipData.newPlainText(label, text);
        PersistableBundle extras = new PersistableBundle();
        extras.putBoolean("android.content.extra.IS_SENSITIVE", true);
        clip.getDescription().setExtras(extras);
        for (Method set : api.getMethods()) {
            if (!set.getName().equals("setPrimaryClip")) continue;
            Class<?>[] types = set.getParameterTypes();
            Object[] args;
            // 不同 Android 版本依次增加了用户、归因标签和显示设备参数。
            if (Arrays.equals(types, new Class<?>[]{ClipData.class, String.class}) && user == 0) {
                args = new Object[]{clip, "com.android.shell"};
            } else if (Arrays.equals(types, new Class<?>[]{ClipData.class, String.class, int.class})) {
                args = new Object[]{clip, "com.android.shell", user};
            } else if (Arrays.equals(types, new Class<?>[]{ClipData.class, String.class, String.class, int.class})) {
                args = new Object[]{clip, "com.android.shell", null, user};
            } else if (Arrays.equals(types, new Class<?>[]{ClipData.class, String.class, String.class, int.class, int.class})) {
                args = new Object[]{clip, "com.android.shell", null, user, 0};
            } else {
                continue;
            }
            // 只核对本次写入的随机标签，不取剪贴板正文。写入被系统忽略时不能粘贴旧内容。
            Method describe = api.getMethod("getPrimaryClipDescription",
                    Arrays.copyOfRange(types, 1, types.length));
            set.invoke(service, args);
            ClipDescription current = (ClipDescription) describe.invoke(service,
                    Arrays.copyOfRange(args, 1, args.length));
            return current != null && label.equals(current.getLabel());
        }
        return false;
    }

    public static void main(String[] args) {
        try {
            String text = new String(Base64.decode(args[0], Base64.DEFAULT), StandardCharsets.UTF_8);
            if (!text.isEmpty() && put(text, Integer.parseInt(args[1]))) {
                System.out.println("RC_CLIP_READY");
            }
        } catch (Exception | LinkageError unavailable) {
            // 不在输出中暴露文字或系统异常。没有成功标记时调用方不会按粘贴键。
        }
        System.exit(0);
    }
}
