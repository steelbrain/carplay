package rs.carplay.receiver

import android.content.Context
import android.graphics.Bitmap
import android.graphics.Canvas
import androidx.core.content.ContextCompat
import java.io.File

/**
 * The host app's icon in the CarPlay dock: square PNGs at 120, 180 and 256 pixels in the app's
 * files, the app's own glyph on the accent color.
 */
object HostIcon {
    val SIZES = listOf(120, 180, 256)

    fun files(context: Context): List<File> = SIZES.map { File(context.filesDir, "host-icon-$it.png") }

    /** Writes the icon. */
    fun setDefault(context: Context) {
        val glyph = ContextCompat.getDrawable(context, R.drawable.ic_screen_glyph)!!
        val background = context.getColor(R.color.icon_background)
        write(context) { canvas, size ->
            canvas.drawColor(background)
            // The glyph is drawn for a 108-unit adaptive icon; scale its centre to fill.
            val inset = -size / 4
            glyph.setBounds(inset, inset, size - inset, size - inset)
            glyph.draw(canvas)
        }
    }

    private fun write(context: Context, draw: (Canvas, Int) -> Unit) {
        for ((size, file) in SIZES.zip(files(context))) {
            val bitmap = Bitmap.createBitmap(size, size, Bitmap.Config.ARGB_8888)
            draw(Canvas(bitmap), size)
            val tmp = File(file.path + ".tmp")
            tmp.outputStream().use { bitmap.compress(Bitmap.CompressFormat.PNG, 100, it) }
            tmp.renameTo(file)
            bitmap.recycle()
        }
    }
}
