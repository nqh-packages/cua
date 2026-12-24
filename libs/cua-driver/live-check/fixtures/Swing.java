// SPDX-License-Identifier: MIT
import java.awt.event.*;
import java.io.*;
import java.nio.charset.StandardCharsets;
import javax.swing.*;
import javax.swing.event.*;

public class Swing {
    static synchronized void log(String text) {
        try (Writer out = new OutputStreamWriter(new FileOutputStream(System.getenv("LIVE_CHECK_LOG"), true), StandardCharsets.UTF_8)) {
            out.write(text + "\n");
        } catch (IOException error) {
            throw new UncheckedIOException(error);
        }
    }

    static JMenuItem item(String title) {
        JMenuItem item = new JMenuItem(title);
        item.addActionListener(e -> log("menu " + title));
        return item;
    }

    public static void main(String[] args) {
        SwingUtilities.invokeLater(() -> {
            JFrame frame = new JFrame("Live check Java");
            JMenuBar bar = new JMenuBar();
            JMenu data = new JMenu("Data");
            data.add(item("Import One"));
            JMenu more = new JMenu("More");
            more.add(item("Deep"));
            data.add(more);
            JMenuItem dialog = new JMenuItem("Ask");
            dialog.addActionListener(e -> {
                log("menu Ask");
                log("dialog " + JOptionPane.showConfirmDialog(frame, "Continue?", "Question", JOptionPane.YES_NO_OPTION));
            });
            data.add(dialog);
            bar.add(data);
            JMenu help = new JMenu("Help");
            help.add(item("About"));
            bar.add(help);
            frame.setJMenuBar(bar);
            JPanel panel = new JPanel(null);
            JButton press = new JButton("Press Me");
            press.setBounds(20, 20, 140, 40);
            press.addActionListener(e -> log("hit Press Me"));
            panel.add(press);
            JTextField field = new JTextField();
            field.setBounds(180, 20, 200, 40);
            field.getAccessibleContext().setAccessibleName("Name");
            field.getDocument().addDocumentListener(new DocumentListener() {
                void changed() { log("field " + field.getText()); }
                public void insertUpdate(DocumentEvent e) { changed(); }
                public void removeUpdate(DocumentEvent e) { changed(); }
                public void changedUpdate(DocumentEvent e) { changed(); }
            });
            panel.add(field);
            frame.add(panel);
            java.awt.Toolkit.getDefaultToolkit().addAWTEventListener(e -> {
                MouseEvent mouse = (MouseEvent) e;
                if (mouse.getID() == MouseEvent.MOUSE_PRESSED) {
                    java.awt.Window at = SwingUtilities.getWindowAncestor(mouse.getComponent());
                    log("raw press in " + (at == frame ? "frame" : "popup") + " " + mouse.getComponent().getClass().getSimpleName() + " at " + mouse.getX() + "," + mouse.getY() + " screen " + mouse.getXOnScreen() + "," + mouse.getYOnScreen());
                }
            }, java.awt.AWTEvent.MOUSE_EVENT_MASK);
            frame.addWindowListener(new WindowAdapter() {
                public void windowActivated(WindowEvent e) { log("activated"); }
            });
            frame.setDefaultCloseOperation(JFrame.EXIT_ON_CLOSE);
            frame.setBounds(120, 120, 500, 300);
            frame.setVisible(true);
            java.awt.Point origin = frame.getLocationOnScreen();
            for (JComponent spot : new JComponent[] {data, help, press, field}) {
                java.awt.Point at = spot.getLocationOnScreen();
                String name = spot instanceof AbstractButton b ? b.getText() : "Name";
                log("spot " + name + " " + (at.x - origin.x + spot.getWidth() / 2) + " " + (at.y - origin.y + spot.getHeight() / 2) + " " + spot.getWidth() + " " + spot.getHeight());
            }
            log("ready");
        });
    }
}
