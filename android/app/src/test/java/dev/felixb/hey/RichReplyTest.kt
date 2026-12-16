package dev.felixb.hey

import org.junit.Assert.assertFalse
import org.junit.Assert.assertTrue
import org.junit.Test

class RichReplyTest {
    @Test fun detectsMathAndDiagramsWithoutTreatingPricesAsMath() {
        assertTrue(hasRichReply("Inline $" + "x^2$."))
        assertTrue(hasRichReply("\\[x^2\\]"))
        assertTrue(hasRichReply("```mermaid\nflowchart TD\nA --> B\n```"))
        assertFalse(hasRichReply("The prices are $5 and $10."))
        assertFalse(hasRichReply("# Plain Markdown\n\n- A list"))
    }
}
