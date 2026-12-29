import React, { useEffect, useRef } from 'react';
import { Animated, StyleSheet, Text, TouchableOpacity, View } from 'react-native';
import type { ChatTimelineItem } from '../domain/chats';
import { useTheme } from '../theme';

const DOT_STEP_MS = 200;

function TypingBubble() {
  const { colors } = useTheme();
  const dots = useRef([0, 1, 2].map(() => new Animated.Value(0.3))).current;

  useEffect(() => {
    const loops = dots.map((dot, i) =>
      Animated.loop(
        Animated.sequence([
          Animated.delay(i * DOT_STEP_MS),
          Animated.timing(dot, { toValue: 1, duration: 2 * DOT_STEP_MS, useNativeDriver: true }),
          Animated.timing(dot, { toValue: 0.3, duration: 2 * DOT_STEP_MS, useNativeDriver: true }),
        ]),
      ),
    );
    loops.forEach(l => l.start());
    return () => loops.forEach(l => l.stop());
  }, [dots]);

  return (
    <View style={[styles.typingBubble, { backgroundColor: colors.surface }]}>
      {dots.map((opacity, i) => (
        <Animated.View
          key={i}
          style={[styles.typingDot, { backgroundColor: colors.textDim, opacity }]}
        />
      ))}
    </View>
  );
}

export function TypingIndicatorRow() {
  return (
    <View style={[styles.msgRow, styles.msgRowLeft]}>
      <TypingBubble />
    </View>
  );
}

const MESSAGE_NOTE = {
  received: null,
  sending: 'Sending…',
  sent: null,
  failed: 'Not delivered',
} as const;

const SENT_PIX_LABEL = {
  sending: 'Pix sending…',
  sent: 'Pix sent',
  failed: 'Pix not delivered',
  sent_elsewhere: 'Pix sent from another device',
  opened: 'Pix opened',
} as const;

export interface ChatMessageRowProps {
  item: ChatTimelineItem;
  onOpenPix: () => void;
}

export function ChatMessageRow({ item, onOpenPix }: ChatMessageRowProps) {
  const { colors } = useTheme();

  if (item.kind === 'message') {
    const mine = item.status !== 'received';
    const note = MESSAGE_NOTE[item.status];
    return (
      <View style={[styles.msgRow, mine ? styles.ownMsgRow : styles.msgRowLeft]}>
        {/* Beside the bubble, so the list does not jump when it goes away. */}
        {note !== null && <Text style={[styles.noteText, { color: colors.textDim }]}>{note}</Text>}
        <View
          style={[
            styles.msgBubble,
            mine
              ? { backgroundColor: colors.accent }
              : [
                  styles.theirBubble,
                  { backgroundColor: colors.surface, borderColor: colors.border },
                ],
          ]}
        >
          <Text style={[styles.bubbleText, { color: mine ? colors.onAccent : colors.text }]}>
            {item.content}
          </Text>
        </View>
      </View>
    );
  }

  switch (item.status) {
    case 'received_new':
      return (
        <View style={[styles.msgRow, styles.msgRowLeft]}>
          <TouchableOpacity
            style={[styles.pixBarFilled, { backgroundColor: colors.accent }]}
            onPress={onOpenPix}
          >
            <Text style={[styles.pixBarFilledText, { color: colors.onAccent }]}>
              New pix · Tap to view
            </Text>
          </TouchableOpacity>
        </View>
      );
    case 'sending':
    case 'sent':
    case 'failed':
    case 'sent_elsewhere':
    case 'opened':
      return (
        <View style={[styles.msgRow, styles.msgRowRight]}>
          <View
            style={[
              styles.pixSentPill,
              { backgroundColor: colors.surface, borderColor: colors.border },
            ]}
          >
            <Text style={[styles.pixSentText, { color: colors.textSecondary }]}>
              {SENT_PIX_LABEL[item.status]}
            </Text>
          </View>
        </View>
      );
  }
}

const styles = StyleSheet.create({
  msgRow: { marginVertical: 3 },
  msgRowRight: { alignItems: 'flex-end' },
  ownMsgRow: { flexDirection: 'row', justifyContent: 'flex-end', alignItems: 'center', gap: 6 },
  noteText: { fontSize: 11 },
  msgRowLeft: { alignItems: 'flex-start' },
  msgBubble: { borderRadius: 18, paddingHorizontal: 14, paddingVertical: 9, maxWidth: '78%' },
  theirBubble: { borderWidth: 1 },
  bubbleText: { fontSize: 16 },
  typingBubble: {
    flexDirection: 'row',
    borderRadius: 18,
    paddingHorizontal: 14,
    paddingVertical: 10,
    gap: 4,
    marginVertical: 2,
  },
  typingDot: {
    width: 8,
    height: 8,
    borderRadius: 4,
  },
  pixBarFilled: {
    borderRadius: 16,
    paddingHorizontal: 16,
    paddingVertical: 12,
  },
  pixBarFilledText: { fontWeight: '700', fontSize: 15 },
  pixSentPill: {
    borderRadius: 16,
    paddingHorizontal: 14,
    paddingVertical: 8,
    borderWidth: 1,
  },
  pixSentText: { fontSize: 13, fontWeight: '600' },
});
