/**
 * @file Canonical Tree-sitter grammar for the Ichor programming language (.ichor)
 * @license MIT
 */

const PREC = {
  OR: 1,
  AND: 2,
  BIT_OR: 3,
  BIT_XOR: 4,
  BIT_AND: 5,
  EQUALITY: 6,
  COMPARE: 7,
  SHIFT: 8,
  ADD: 9,
  MUL: 10,
  CAST: 11,
  UNARY: 12,
  POSTFIX: 13,
};

module.exports = grammar({
  name: 'ichor',

  extras: $ => [
    /\s/,
    $.line_comment,
    $.block_comment,
  ],

  word: $ => $.identifier,

  conflicts: $ => [
    [$.struct_literal, $._expression],
  ],

  rules: {
    source_file: $ => repeat($._item),

    _item: $ => choice(
      $.import_declaration,
      $.struct_definition,
      $.function_definition,
    ),

    import_declaration: $ => seq(
      'import',
      field('path', $.module_path),
      ';',
    ),

    module_path: $ => seq(
      $.identifier,
      repeat(seq('::', $.identifier)),
    ),

    struct_definition: $ => seq(
      'struct',
      field('name', $.identifier),
      '{',
      optional(seq(
        $.field_definition,
        repeat(seq(',', $.field_definition)),
        optional(','),
      )),
      '}',
    ),

    field_definition: $ => seq(
      field('name', $.identifier),
      ':',
      field('type', $._type),
    ),

    function_definition: $ => seq(
      'fn',
      field('name', $.identifier),
      field('parameters', $.parameter_list),
      optional(seq('->', field('return_type', $._type))),
      field('body', $.block),
    ),

    parameter_list: $ => seq(
      '(',
      optional(seq(
        $.parameter,
        repeat(seq(',', $.parameter)),
        optional(','),
      )),
      ')',
    ),

    parameter: $ => seq(
      optional('mut'),
      field('name', $.identifier),
      ':',
      field('type', $._type),
    ),

    _type: $ => choice(
      $.primitive_type,
      $.unit_type,
      $.reference_type,
      $.box_type,
      $.array_type,
      $.type_identifier,
    ),

    primitive_type: _ => choice('i64', 'i32', 'u64', 'f64', 'bool'),

    unit_type: _ => seq('(', ')'),

    reference_type: $ => seq(
      '&',
      optional('mut'),
      field('inner', $._type),
    ),

    box_type: $ => seq(
      'Box',
      '<',
      field('inner', $._type),
      '>',
    ),

    array_type: $ => seq(
      '[',
      field('element', $._type),
      ';',
      field('length', $.integer_literal),
      ']',
    ),

    type_identifier: $ => $.identifier,

    block: $ => seq(
      '{',
      repeat($._statement),
      optional($._expression),
      '}',
    ),

    _statement: $ => choice(
      $.let_statement,
      $.assignment_statement,
      $.if_statement,
      $.while_statement,
      $.return_statement,
      $.break_statement,
      $.continue_statement,
      $.expression_statement,
    ),

    let_statement: $ => seq(
      'let',
      optional('mut'),
      field('name', $.identifier),
      optional(seq(':', field('type', $._type))),
      '=',
      field('value', $._expression),
      ';',
    ),

    assignment_statement: $ => seq(
      field('left', $._expression),
      field('operator', choice('=', '+=', '-=', '*=', '/=')),
      field('right', $._expression),
      ';',
    ),

    if_statement: $ => seq(
      'if',
      field('condition', $._expression),
      field('consequence', $.block),
      optional(seq(
        'else',
        field('alternative', choice($.if_statement, $.block)),
      )),
    ),

    while_statement: $ => seq(
      'while',
      field('condition', $._expression),
      field('body', $.block),
    ),

    return_statement: $ => seq(
      'return',
      optional($._expression),
      ';',
    ),

    break_statement: _ => seq('break', ';'),

    continue_statement: _ => seq('continue', ';'),

    expression_statement: $ => seq($._expression, ';'),

    _expression: $ => choice(
      $.binary_expression,
      $.unary_expression,
      $.borrow_expression,
      $.deref_expression,
      $.cast_expression,
      $.call_expression,
      $.field_expression,
      $.index_expression,
      $.struct_literal,
      $.array_literal,
      $.array_repeat,
      $.parenthesized_expression,
      $.unit_literal,
      $.boolean_literal,
      $.float_literal,
      $.integer_literal,
      $.identifier,
    ),

    binary_expression: $ => choice(
      prec.left(PREC.OR, seq(field('left', $._expression), '||', field('right', $._expression))),
      prec.left(PREC.AND, seq(field('left', $._expression), '&&', field('right', $._expression))),
      prec.left(PREC.BIT_OR, seq(field('left', $._expression), '|', field('right', $._expression))),
      prec.left(PREC.BIT_XOR, seq(field('left', $._expression), '^', field('right', $._expression))),
      prec.left(PREC.BIT_AND, seq(field('left', $._expression), '&', field('right', $._expression))),
      prec.left(PREC.EQUALITY, seq(field('left', $._expression), choice('==', '!='), field('right', $._expression))),
      prec.left(PREC.COMPARE, seq(field('left', $._expression), choice('<', '<=', '>', '>='), field('right', $._expression))),
      prec.left(PREC.SHIFT, seq(field('left', $._expression), choice('<<', '>>'), field('right', $._expression))),
      prec.left(PREC.ADD, seq(field('left', $._expression), choice('+', '-'), field('right', $._expression))),
      prec.left(PREC.MUL, seq(field('left', $._expression), choice('*', '/', '%'), field('right', $._expression))),
    ),

    unary_expression: $ => prec(PREC.UNARY, seq(
      field('operator', choice('-', '!')),
      field('operand', $._expression),
    )),

    borrow_expression: $ => prec(PREC.UNARY, seq(
      '&',
      optional('mut'),
      field('operand', $._expression),
    )),

    deref_expression: $ => prec(PREC.UNARY, seq(
      '*',
      field('operand', $._expression),
    )),

    cast_expression: $ => prec.left(PREC.CAST, seq(
      field('value', $._expression),
      'as',
      field('type', $._type),
    )),

    call_expression: $ => prec(PREC.POSTFIX, seq(
      field('function', $.identifier),
      field('arguments', $.argument_list),
    )),

    argument_list: $ => seq(
      '(',
      optional(seq(
        $._expression,
        repeat(seq(',', $._expression)),
        optional(','),
      )),
      ')',
    ),

    field_expression: $ => prec.left(PREC.POSTFIX, seq(
      field('value', $._expression),
      '.',
      field('field', $.identifier),
    )),

    index_expression: $ => prec.left(PREC.POSTFIX, seq(
      field('value', $._expression),
      '[',
      field('index', $._expression),
      ']',
    )),

    struct_literal: $ => seq(
      field('name', $.identifier),
      '{',
      optional(seq(
        $.field_initializer,
        repeat(seq(',', $.field_initializer)),
        optional(','),
      )),
      '}',
    ),

    field_initializer: $ => seq(
      field('name', $.identifier),
      ':',
      field('value', $._expression),
    ),

    array_literal: $ => seq(
      '[',
      optional(seq(
        $._expression,
        repeat(seq(',', $._expression)),
        optional(','),
      )),
      ']',
    ),

    array_repeat: $ => seq(
      '[',
      field('value', $._expression),
      ';',
      field('length', $.integer_literal),
      ']',
    ),

    parenthesized_expression: $ => seq('(', $._expression, ')'),

    unit_literal: _ => seq('(', ')'),

    boolean_literal: _ => choice('true', 'false'),

    float_literal: _ => token(/[0-9][0-9_]*\.[0-9][0-9_]*/),

    integer_literal: _ => token(choice(
      /0[xX][0-9a-fA-F_]+/,
      /[0-9][0-9_]*/,
    )),

    identifier: _ => /[a-zA-Z_][a-zA-Z0-9_]*/,

    line_comment: _ => token(seq('//', /.*/)),

    block_comment: _ => token(seq(
      '/*',
      /[^*]*\*+([^/*][^*]*\*+)*/,
      '/',
    )),
  },
});
