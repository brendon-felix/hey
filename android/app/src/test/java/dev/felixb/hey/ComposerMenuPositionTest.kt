package dev.felixb.hey

import androidx.compose.ui.unit.IntOffset
import androidx.compose.ui.unit.IntRect
import androidx.compose.ui.unit.IntSize
import androidx.compose.ui.unit.LayoutDirection
import org.junit.Assert.assertEquals
import org.junit.Test

class ComposerMenuPositionTest {
    private val position = ComposerMenuPosition(gap = 4)
    private val window = IntSize(400, 800)
    private val menu = IntSize(224, 152)

    @Test
    fun followsTheComposerAboveTheKeyboard() {
        fun locate(top: Int) = position.calculatePosition(IntRect(12, top, 388, top + 64), window,
            LayoutDirection.Ltr, menu)
        assertEquals(IntOffset(12, 564), locate(720))
        assertEquals(IntOffset(12, 264), locate(420))
    }

    @Test
    fun alignsToTheStartAndStaysInsideTheWindow() {
        assertEquals(IntOffset(164, 264), position.calculatePosition(IntRect(12, 420, 388, 484), window,
            LayoutDirection.Rtl, menu))
        assertEquals(IntOffset(176, 0), position.calculatePosition(IntRect(210, 80, 388, 144), window,
            LayoutDirection.Ltr, menu))
    }
}
