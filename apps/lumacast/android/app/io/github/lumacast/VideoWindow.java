package io.github.lumacast;

import android.app.Activity;
import android.graphics.PixelFormat;
import android.graphics.Point;
import android.view.Gravity;
import android.view.Surface;
import android.view.SurfaceHolder;
import android.view.SurfaceView;
import android.view.WindowManager;

import java.util.concurrent.CountDownLatch;
import java.util.concurrent.TimeUnit;

/**
 * The picture while casting. The decoder draws straight into this window, which lies over
 * the app's own screen: copying every frame through the app is far too slow on TV boxes.
 * It takes no keys or touches, so the app underneath keeps getting them.
 */
public final class VideoWindow implements SurfaceHolder.Callback {
    private static VideoWindow shown;
    /** Parts of the screen the app needs for its controls, in 1/1000 of the height. */
    private static int top, bottom;

    private final Activity activity;
    private final int width, height;
    private final CountDownLatch ready = new CountDownLatch(1);
    private SurfaceView view;
    private volatile Surface surface;

    private VideoWindow(Activity activity, int width, int height) {
        this.activity = activity;
        this.width = width;
        this.height = height;
    }

    /** Shows the window; true once something can be drawn into it. */
    public static boolean open(final Activity a, int width, int height) throws InterruptedException {
        final VideoWindow w = new VideoWindow(a, width, height);
        a.runOnUiThread(new Runnable() {
            @Override public void run() {
                removeShown();
                try {
                    w.view = new SurfaceView(a);
                    w.view.getHolder().addCallback(w);
                    a.getWindowManager().addView(w.view, w.layout());
                    shown = w;
                } catch (RuntimeException e) {
                    android.util.Log.w("Lumacast", "no video window", e);
                    w.ready.countDown();
                }
            }
        });
        w.ready.await(3, TimeUnit.SECONDS);
        if (w.surface != null) return true;
        close(a);
        return false;
    }

    /** Where to draw, or null while the app is in the background. */
    public static Surface surface() {
        VideoWindow w = shown;
        return w == null ? null : w.surface;
    }

    public static void close(Activity a) {
        a.runOnUiThread(new Runnable() {
            @Override public void run() {
                removeShown();
            }
        });
    }

    /** Makes room for the app's controls. */
    public static void insets(Activity a, final int newTop, final int newBottom) {
        a.runOnUiThread(new Runnable() {
            @Override public void run() {
                if (top == newTop && bottom == newBottom) return;
                top = newTop;
                bottom = newBottom;
                if (shown != null) shown.activity.getWindowManager().updateViewLayout(shown.view, shown.layout());
            }
        });
    }

    private static void removeShown() {
        if (shown == null) return;
        shown.surface = null;
        try {
            shown.activity.getWindowManager().removeViewImmediate(shown.view);
        } catch (RuntimeException ignored) {
            // The activity already went away and took the window along.
        }
        shown = null;
    }

    /** The largest area with the picture's shape between the controls. */
    private WindowManager.LayoutParams layout() {
        Point screen = new Point();
        activity.getWindowManager().getDefaultDisplay().getRealSize(screen);
        int above = screen.y * top / 1000;
        int room = screen.y - above - screen.y * bottom / 1000;
        int w = Math.min(screen.x, room * width / height);
        int h = Math.min(room, screen.x * height / width);
        WindowManager.LayoutParams p = new WindowManager.LayoutParams(w, h,
                WindowManager.LayoutParams.TYPE_APPLICATION_PANEL,
                WindowManager.LayoutParams.FLAG_NOT_FOCUSABLE | WindowManager.LayoutParams.FLAG_NOT_TOUCHABLE
                        | WindowManager.LayoutParams.FLAG_LAYOUT_IN_SCREEN | WindowManager.LayoutParams.FLAG_LAYOUT_NO_LIMITS
                        | WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON,
                PixelFormat.TRANSLUCENT);
        p.gravity = Gravity.TOP | Gravity.LEFT;
        p.x = (screen.x - w) / 2;
        p.y = above + (room - h) / 2;
        p.token = activity.getWindow().getDecorView().getWindowToken();
        p.setTitle("LumaCast video");
        return p;
    }

    @Override public void surfaceCreated(SurfaceHolder holder) {
        surface = holder.getSurface();
        ready.countDown();
    }

    @Override public void surfaceChanged(SurfaceHolder holder, int format, int w, int h) {
    }

    @Override public void surfaceDestroyed(SurfaceHolder holder) {
        surface = null;
    }
}
